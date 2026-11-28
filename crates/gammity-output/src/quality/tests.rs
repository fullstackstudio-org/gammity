use gammity_config::model::{QualityDefaults, StreamQuality};
use gammity_core::StreamEventKind as K;

use super::monitor::{LUMA_HEIGHT, LUMA_WIDTH, Selection, ffmpeg_args};
use super::*;

/// Captured stderr of ffmpeg 9.0.1 running the monitor's filter graph (`video: full`,
/// `audio: loudness`, two audio PIDs) on a 10 s test stream: black 2.0-4.5 s (the black part
/// is frozen too), a frozen picture 6.0-8.0 s, PID 257 silent 5.0-8.5 s, PID 258 at -3 LUFS.
const FFMPEG9_FULL: &str = include_str!("fixtures/ffmpeg9-full.txt");
/// The same graph and stream with ffmpeg 8.0.1 (Ubuntu 26.04), which logs `freezedetect` and
/// `silencedetect` under their filter names.
const FFMPEG8_FULL: &str = include_str!("fixtures/ffmpeg8-full.txt");

fn quality(json: &str) -> EffectiveQuality {
    let s: StreamQuality = serde_json::from_str(json).expect("json");
    s.resolve(&QualityDefaults::default()).expect("enabled")
}

fn kinds(t: &[Transition]) -> Vec<(K, Option<u16>)> {
    t.iter().map(|t| (t.kind, t.pid)).collect()
}

#[test]
fn the_captured_logs_yield_the_expected_reports() {
    for log in [FFMPEG9_FULL, FFMPEG8_FULL] {
        captured_log_yields_the_expected_reports(log);
    }
}

fn captured_log_yields_the_expected_reports(log: &str) {
    let events: Vec<FfEvent> = log.lines().filter_map(parse_line).collect();
    let edges: Vec<&FfEvent> = events
        .iter()
        .filter(|e| !matches!(e, FfEvent::Loudness { .. }))
        .collect();
    assert_eq!(
        edges,
        vec![
            &FfEvent::BlackStart,
            &FfEvent::FreezeStart { t: 2.010_022 },
            &FfEvent::BlackEnd,
            &FfEvent::FreezeEnd,
            &FfEvent::SilenceStart {
                pid: 257,
                t: 5.026_771
            },
            &FfEvent::FreezeStart { t: 6.530_022 },
            &FfEvent::FreezeEnd,
            &FfEvent::SilenceEnd { pid: 257 },
        ]
    );
    let loud: Vec<_> = events
        .iter()
        .filter_map(|e| match e {
            FfEvent::Loudness {
                pid, short_term, ..
            } => Some((*pid, *short_term)),
            _ => None,
        })
        .collect();
    assert!(loud.len() > 150, "{} loudness lines", loud.len());
    // PID 258 is a full-scale sine: about -3 LUFS once the 3 s window is full.
    let last_258 = loud.iter().rev().find(|(p, _)| *p == 258).expect("258");
    assert!((last_258.1 + 3.4).abs() < 0.5, "{last_258:?}");
}

/// Replays the captured log with 100 ms per loudness line of PID 257 as the clock.
#[test]
fn replaying_the_logs_gives_starts_and_ends_in_order() {
    for log in [FFMPEG9_FULL, FFMPEG8_FULL] {
        replaying_gives_starts_and_ends_in_order(log);
    }
}

fn replaying_gives_starts_and_ends_in_order(log: &str) {
    let q = quality(
        r#"{ "enabled": true, "video": "full", "black": { "min_duration_s": 1 },
             "freeze": { "min_duration_s": 1 }, "silence": { "min_duration_s": 2 },
             "loudness": { "min_duration_s": 2 } }"#,
    );
    let mut t = Tracker::new(thresholds(&q));
    t.set_tracks(vec![
        (257, Some("deu".into()), "mp2".into()),
        (258, Some("eng".into()), "mp2".into()),
    ]);
    let mut now = 1_000_000u64;
    let mut out = Vec::new();
    for ev in log.lines().filter_map(parse_line) {
        if let FfEvent::Loudness { pid: 257, .. } = ev {
            now += 100;
        }
        out.extend(t.on_ff(ev, now));
    }
    let got = kinds(&out);
    let video: Vec<_> = got
        .iter()
        .filter(|(_, pid)| pid.is_none())
        .copied()
        .collect();
    let audio: Vec<_> = got
        .iter()
        .filter(|(_, pid)| pid.is_some())
        .copied()
        .collect();
    // The freeze inside the black part is not reported: it ended with the black.
    assert_eq!(
        video,
        vec![
            (K::BlackStart, None),
            (K::BlackEnd, None),
            (K::FreezeStart, None),
            (K::FreezeEnd, None),
        ],
        "{out:#?}"
    );
    // PID 258 is a loud sine: out of range once 2 s above -18 LUFS.
    assert_eq!(
        audio,
        vec![
            (K::LoudnessOutOfRange, Some(258)),
            (K::SilenceStart, Some(257)),
            (K::SilenceEnd, Some(257)),
        ],
        "{out:#?}"
    );
    let black = out.iter().find(|t| t.kind == K::BlackStart).expect("black");
    let end = out.iter().find(|t| t.kind == K::BlackEnd).expect("end");
    let lasted = end.since_ms - black.since_ms;
    assert!((2000..=3000).contains(&lasted), "black lasted {lasted} ms");
}

#[test]
fn black_needs_its_minimum_duration() {
    let q = quality(r#"{ "enabled": true, "video": "full", "black": { "min_duration_s": 2 } }"#);
    let mut t = Tracker::new(thresholds(&q));
    assert!(t.on_ff(FfEvent::BlackStart, 10_000).is_empty());
    assert!(t.poll(11_000).is_empty());
    // Shorter than the minimum: nothing at all.
    assert!(t.on_ff(FfEvent::BlackEnd, 11_500).is_empty());
    assert!(t.on_ff(FfEvent::BlackStart, 20_000).is_empty());
    let started = t.poll(22_000);
    assert_eq!(kinds(&started), vec![(K::BlackStart, None)]);
    assert_eq!(started[0].since_ms, 20_000);
    assert_eq!(t.level(), QualityLevel::Black);
    let ended = t.on_ff(FfEvent::BlackEnd, 25_000);
    assert_eq!(kinds(&ended), vec![(K::BlackEnd, None)]);
    assert_eq!(ended[0].started_ms, Some(20_000));
    assert_eq!(t.level(), QualityLevel::Ok);
}

fn picture(level: u8, pattern: bool) -> Vec<u8> {
    (0..LUMA_WIDTH * LUMA_HEIGHT)
        .map(|i| {
            if pattern {
                u8::try_from((i * 7) % 200).unwrap_or(0) + level
            } else {
                level
            }
        })
        .collect()
}

#[test]
fn keyframe_checks_find_black_and_frozen_pictures() {
    let q = quality(
        r#"{ "enabled": true, "black": { "min_duration_s": 4 }, "freeze": { "min_duration_s": 6 } }"#,
    );
    let mut t = Tracker::new(thresholds(&q));
    let mut out = Vec::new();
    let mut now = 0;
    // Moving picture: no two the same.
    for k in 0..5u8 {
        out.extend(t.on_luma(&picture(k * 5, true), now));
        now += 2000;
    }
    assert!(out.is_empty(), "{out:?}");
    // Black (limited range: luma 16) for 6 s.
    for _ in 0..4 {
        out.extend(t.on_luma(&picture(16, false), now));
        now += 2000;
    }
    assert_eq!(kinds(&out), vec![(K::BlackStart, None)]);
    // A still (non-black) picture for 8 s.
    out.clear();
    for _ in 0..5 {
        out.extend(t.on_luma(&picture(40, true), now));
        now += 2000;
    }
    assert_eq!(
        kinds(&out),
        vec![(K::BlackEnd, None), (K::FreezeStart, None)],
        "{out:#?}"
    );
    out.clear();
    out.extend(t.on_luma(&picture(3, true), now));
    assert_eq!(kinds(&out), vec![(K::FreezeEnd, None)]);
}

#[test]
fn a_black_picture_hides_the_freeze_until_the_black_ends() {
    let q = quality(
        r#"{ "enabled": true, "black": { "min_duration_s": 1 }, "freeze": { "min_duration_s": 1 } }"#,
    );
    let mut t = Tracker::new(thresholds(&q));
    let mut out = Vec::new();
    out.extend(t.on_ff(FfEvent::BlackStart, 0));
    out.extend(t.poll(1000));
    out.extend(t.on_ff(FfEvent::FreezeStart { t: 0.0 }, 1500));
    assert_eq!(kinds(&out), vec![(K::BlackStart, None)]);
    assert_eq!(t.level(), QualityLevel::Black);
    // The black ends but the (now grey) picture stays frozen: the freeze shows a second
    // later.
    let out = t.on_ff(FfEvent::BlackEnd, 3000);
    assert_eq!(kinds(&out), vec![(K::BlackEnd, None)]);
    assert_eq!(t.level(), QualityLevel::Frozen);
    assert!(t.poll(3500).is_empty());
    assert_eq!(kinds(&t.poll(4000)), vec![(K::FreezeStart, None)]);
}

fn loud(pid: u16, short_term: f64) -> FfEvent {
    FfEvent::Loudness {
        pid,
        momentary: short_term,
        short_term,
        integrated: short_term,
        true_peak: Some(-1.0),
    }
}

#[test]
fn loudness_out_of_range_needs_its_duration_and_silence_is_not_quiet() {
    let q = quality(
        r#"{ "enabled": true, "loudness": { "target_lufs": -23, "tolerance_lu": 3, "min_duration_s": 2 } }"#,
    );
    let mut t = Tracker::new(thresholds(&q));
    t.set_tracks(vec![(300, None, "aac".into())]);
    let mut out = Vec::new();
    let mut now = 0;
    // Too quiet for 1.5 s, then back: nothing.
    for _ in 0..15 {
        out.extend(t.on_ff(loud(300, -30.0), now));
        now += 100;
    }
    out.extend(t.on_ff(loud(300, -23.0), now));
    assert!(out.is_empty(), "{out:?}");
    // Too loud for 3 s.
    for _ in 0..30 {
        now += 100;
        out.extend(t.on_ff(loud(300, -15.0), now));
    }
    assert_eq!(kinds(&out), vec![(K::LoudnessOutOfRange, Some(300))]);
    assert_eq!(out[0].loudness, Some(LoudnessState::Loud));
    assert_eq!(t.level(), QualityLevel::Loud);
    // Silence ends the loudness problem and is reported as silence only.
    out.clear();
    out.extend(t.on_ff(FfEvent::SilenceStart { pid: 300, t: 0.0 }, now));
    for _ in 0..30 {
        now += 100;
        out.extend(t.on_ff(loud(300, -120.7), now));
    }
    assert_eq!(
        kinds(&out),
        vec![
            (K::LoudnessInRange, Some(300)),
            (K::SilenceStart, Some(300))
        ]
    );
    assert_eq!(t.level(), QualityLevel::Silent);
    let history = &t.tracks()[0].history;
    assert!(history.len() >= 7, "{}", history.len());
    assert_eq!(history.back().map(|(_, v)| *v), Some(None));
}

#[test]
fn an_interruption_ends_every_open_condition() {
    let q = quality(r#"{ "enabled": true, "black": { "min_duration_s": 1 } }"#);
    let mut t = Tracker::new(thresholds(&q));
    t.set_tracks(vec![(300, None, "aac".into())]);
    t.on_ff(FfEvent::BlackStart, 0);
    t.poll(2000);
    t.on_ff(FfEvent::SilenceStart { pid: 300, t: 0.0 }, 2000);
    let out = t.interrupt(5000, "the stream stopped sending");
    assert_eq!(
        kinds(&out),
        vec![(K::BlackEnd, None), (K::SilenceEnd, Some(300))]
    );
    assert!(out[0].reason.starts_with("the stream stopped sending"));
    assert_eq!(t.level(), QualityLevel::Ok);
}

#[test]
fn luma_helpers() {
    assert!(tracker::black_share(&[16, 17, 30, 200], 0.1) > 0.74);
    assert!(tracker::black_share(&[16, 17, 30, 200], 0.1) < 0.76);
    assert_eq!(tracker::mean_abs_diff(&[1, 2, 3], &[1, 2, 6]), Some(1.0));
    assert_eq!(tracker::mean_abs_diff(&[1], &[1, 2]), None);
}

#[test]
fn the_handle_keeps_incidents_and_counts() {
    let q = quality(r#"{ "enabled": true, "video": "full", "black": { "min_duration_s": 1 } }"#);
    let events = gammity_core::StreamEvents::new();
    let mut rx = events.subscribe();
    let h = QualityHandle::new(StreamId::new("s"), &q, events);
    h.set_unavailable(None);
    h.update(|t| t.on_ff(FfEvent::BlackStart, 1000));
    h.update(|t| t.poll(2500));
    assert_eq!(h.snapshot().level, QualityLevel::Black);
    h.update(|t| t.on_ff(FfEvent::BlackEnd, 4000));
    let s = h.snapshot();
    assert_eq!(s.level, QualityLevel::Ok);
    assert_eq!(s.count(IncidentKind::Black), 1);
    assert_eq!(s.incidents.len(), 1);
    assert_eq!(s.incidents[0].started_ms, 1000);
    assert_eq!(s.incidents[0].ended_ms, Some(4000));
    assert_eq!(rx.try_recv().expect("event").kind, K::BlackStart);
    assert_eq!(rx.try_recv().expect("event").kind, K::BlackEnd);
    h.set_unavailable(Some("no data".into()));
    assert_eq!(h.snapshot().level, QualityLevel::Unavailable);
}

#[test]
fn the_filter_graph_follows_the_modes_and_tracks() {
    let sel = Selection {
        video: Some((256, gammity_ts::Codec::H264)),
        audio: vec![
            (257, Some("deu".into()), "mp2".into()),
            (258, None, "ac3".into()),
        ],
    };
    let q = quality(r#"{ "enabled": true, "video": "full", "audio": "loudness" }"#);
    let args = ffmpeg_args(&sel, &q).expect("args").join(" ");
    assert!(args.contains("[0:i:256]blackdetect@vb=d=1:pix_th=0.1,metadata@vm=mode=print,freezedetect@vf=n=-60dB:d=5[vo]"), "{args}");
    assert!(
        args.contains("[0:i:257]silencedetect@s257=n=-60dB:d=5,ametadata@m257=mode=print,ebur128@l257=peak=true[a257]"),
        "{args}"
    );
    assert!(args.contains("-map [a258] -f null -"), "{args}");
    let q = quality(r#"{ "enabled": true, "video": "keyframes", "audio": "silence" }"#);
    let args = ffmpeg_args(&sel, &q).expect("args").join(" ");
    assert!(
        !args.contains("blackdetect") && !args.contains("ebur128"),
        "{args}"
    );
    let q = quality(r#"{ "enabled": true, "video": "keyframes", "audio": "off" }"#);
    assert!(ffmpeg_args(&sel, &q).is_none());
}
