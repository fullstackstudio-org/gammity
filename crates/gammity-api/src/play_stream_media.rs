//! `GET /api/v1/streams/{id}/media`: the tracks a stream takes in and the tracks it sends, for
//! the "Input media info" and "Output media info" panels of the dashboard.
//!
//! The track ids are the ones of track selection (`?tracks=a2`) and `media_info.json`: a letter
//! per kind (`v`, `a`, `l`, `t`) and the number among the streams of that kind, counted from 1
//! in PMT order. Everything comes from data the engine already keeps:
//!
//! - the PSI tree and the per-PID bit rates of the analyzers: of the active input for the
//!   input side, of the outgoing stream for the output side (for a stream that is transcoded
//!   inline: the source part and the primary rendition, like `media_info.json`);
//! - the cached sample of the media ([`super::media_sample`]) for the picture size, the frame
//!   rate, the scan type and the audio format. The sample reads the bus of a stream; the
//!   input analyzer sees the stream before processing, so a track of the input gets the
//!   properties of the track of the sampled stream with the same PID, else of the track at
//!   the same place among those of its kind when both sides have equally many of them.
//!
//! Nothing is sampled per request: the cache serves a complete sample for
//! [`super::media_sample::FULL_TTL`], and a request that finds none reads the bus for at most
//! [`SAMPLE_FOR`], sharing that reading with concurrent requests.

use std::sync::Arc;

use gammity_core::StreamId;
use gammity_ts::psi::pmt::{Codec, StreamKind};

use super::flussonic::{Facts, StreamFacts, audio_codec, captions};
use super::media_sample::{SAMPLE_FOR, Sample, Targets};
use crate::ApiState;
use crate::dto::{
    InputMedia, MediaRendition, MediaTrack, MediaTrackKind, OutputMedia, StreamMedia,
};
use crate::inline_facade::{Facade, Facet};

/// One transport stream as the analyzer and the sampler know it.
#[derive(Debug, Clone)]
struct Side {
    /// The programme looked at.
    program: u16,
    /// Its streams with their bit rates.
    facts: Facts,
    /// What sampling the bus of the stream found.
    sample: Arc<Sample>,
    /// Bit rate of the whole transport stream, bits per second.
    total_bps: u64,
}

/// The programme to describe among the PMTs of an analyzer: `prefer` when it has one, else the
/// first.
fn pick(
    pmts: &[gammity_core::analyzer::psi::PmtEntry],
    prefer: Option<u16>,
) -> Option<&gammity_core::analyzer::psi::PmtEntry> {
    prefer
        .and_then(|p| pmts.iter().find(|e| e.pmt.program_number == p))
        .or_else(|| pmts.first())
}

/// What an analyzer knows of one programme.
struct Probe {
    program: u16,
    facts: Facts,
    total_bps: u64,
    targets: Targets,
    signature: u64,
}

/// The facts of the programme of the analyzer `handle` (see [`pick`]), without a sample.
fn probe(handle: &gammity_core::AnalyzerHandle, prefer: Option<u16>) -> Option<Probe> {
    let tree = handle.psi_tree()?;
    let entry = pick(&tree.psi.pmts, prefer)?;
    let snapshot = handle.snapshot();
    Some(Probe {
        program: entry.pmt.program_number,
        facts: Facts::new(entry, tree.si.sdt_actual.as_ref(), "", &snapshot.pids),
        total_bps: snapshot.bitrate_bps,
        targets: Targets::of(&entry.pmt),
        signature: Targets::signature(&entry.pmt),
    })
}

/// The outgoing stream of `target` (a lowered stream id): its programme, bit rates and a sample
/// of its bus. `None` while it does not run or has no PMT yet.
async fn look(api: &ApiState, target: &str, prefer: Option<u16>) -> Option<Side> {
    let handle = api.hub().analyzer(target, None).ok()??;
    let p = probe(&handle, prefer)?;
    let publisher = api.runtime().view().publisher(&StreamId::new(target))?;
    let sample = api
        .media()
        .sample(target, p.signature, &p.targets, &publisher.bus, SAMPLE_FOR)
        .await;
    Some(Side {
        program: p.program,
        facts: p.facts,
        sample,
        total_bps: p.total_bps,
    })
}

/// The streams of `kind` of a programme, in PMT order.
fn of_kind(facts: &Facts, kind: StreamKind) -> Vec<&StreamFacts> {
    facts
        .streams
        .iter()
        .filter(|s| s.codec.kind() == kind)
        .collect()
}

/// The stream of `theirs` that is the counterpart of `s`, the `index`-th of `mine_count` streams
/// of its kind: the one with the same PID, else the one at the same place when both sides have
/// equally many streams of the kind.
fn counterpart<'a>(
    theirs: &[&'a StreamFacts],
    s: &StreamFacts,
    index: usize,
    mine_count: usize,
) -> Option<&'a StreamFacts> {
    theirs
        .iter()
        .find(|t| t.pid == s.pid)
        .copied()
        .or_else(|| (theirs.len() == mine_count).then(|| theirs.get(index).copied())?)
}

/// The short name of a video codec.
fn video_name(codec: Codec) -> &'static str {
    match codec {
        Codec::H264 => "h264",
        Codec::Hevc => "hevc",
        Codec::Mpeg1Video => "mpeg1video",
        Codec::Mpeg2Video => "mpeg2video",
        _ => "mpeg4",
    }
}

/// Two decimals, like `25` and `41.67`.
fn round2(v: f64) -> f64 {
    (v * 100.0).round() / 100.0
}

/// The kinds in the order the panels list them, with their track kind and id letter.
const KINDS: [(StreamKind, MediaTrackKind, char); 4] = [
    (StreamKind::Video, MediaTrackKind::Video, 'v'),
    (StreamKind::Audio, MediaTrackKind::Audio, 'a'),
    (StreamKind::Subtitle, MediaTrackKind::Subtitle, 'l'),
    (StreamKind::Teletext, MediaTrackKind::Teletext, 't'),
];

/// The tracks of `side`. Their media properties come from the sample of `props` (the side that
/// was sampled: the same stream for the output, the stream's bus for the input); `source` is the
/// input side, to tell where a PID changed.
fn tracks_of(side: &Side, props: &Side, source: Option<&Side>) -> Vec<MediaTrack> {
    let mut tracks = Vec::new();
    for (kind, track_kind, letter) in KINDS {
        let mine = of_kind(&side.facts, kind);
        let theirs = of_kind(&props.facts, kind);
        let origin = source.map(|s| of_kind(&s.facts, kind));
        for (i, s) in mine.iter().enumerate() {
            let twin = counterpart(&theirs, s, i, mine.len());
            let video = twin
                .and_then(|t| props.sample.video.as_ref().filter(|(pid, _)| *pid == t.pid))
                .map(|(_, v)| v);
            let audio = twin.and_then(|t| props.sample.audio.get(&t.pid));
            let source_pid = origin
                .as_ref()
                .and_then(|o| counterpart(o, s, i, mine.len()))
                .map(|o| o.pid)
                .filter(|pid| *pid != s.pid);
            let codec = match kind {
                StreamKind::Video => video_name(s.codec),
                StreamKind::Audio => audio_codec(s.codec, audio.and_then(|a| a.layer)),
                StreamKind::Subtitle => "subtitle",
                _ => "teletext",
            };
            tracks.push(MediaTrack {
                id: format!("{letter}{}", i + 1),
                kind: track_kind,
                codec: codec.to_owned(),
                pid: s.pid,
                source_pid,
                bitrate_bps: s.bitrate_bps,
                language: s.language.clone(),
                width: video.and_then(|v| v.width),
                height: video.and_then(|v| v.height),
                fps: video.and_then(|v| v.fps).map(round2),
                progressive: video.and_then(|v| v.progressive),
                profile: video.and_then(|v| v.profile.clone()),
                level: video.and_then(|v| v.level.clone()),
                pix_fmt: video.and_then(|v| v.pix_fmt.clone()),
                gop: video.and_then(|v| v.avg_gop),
                captions: if kind == StreamKind::Video {
                    captions(s.captions)
                        .into_iter()
                        .map(str::to_owned)
                        .collect()
                } else {
                    Vec::new()
                },
                channels: audio.map(|a| a.channels),
                sample_rate: audio.map(|a| a.sample_rate),
            });
        }
    }
    tracks
}

/// The two sides of a stream and its renditions, put together. `input` is the side of the
/// active input and the side that was sampled for it.
fn compose(
    stream: &str,
    running: bool,
    active_input: Option<String>,
    input: Option<(&Side, &Side)>,
    output: Option<&Side>,
    renditions: Vec<MediaRendition>,
) -> StreamMedia {
    StreamMedia {
        stream: stream.to_owned(),
        running,
        input: InputMedia {
            input: input.and(active_input),
            program: input.map(|(i, _)| i.program),
            tracks: input
                .map(|(side, sampled)| tracks_of(side, sampled, None))
                .unwrap_or_default(),
        },
        output: OutputMedia {
            program: output.map(|o| o.program),
            tracks: output
                .map(|o| tracks_of(o, o, input.map(|(i, _)| i)))
                .unwrap_or_default(),
            renditions,
        },
    }
}

/// The compact entry of a rendition: its first video track and its bit rate.
fn rendition_of(id: &str, primary: bool, side: Option<&Side>) -> MediaRendition {
    MediaRendition {
        id: id.to_owned(),
        primary,
        bitrate_bps: side.map_or(0, |s| s.total_bps),
        video: side.and_then(|s| {
            tracks_of(s, s, None)
                .into_iter()
                .find(|t| t.kind == MediaTrackKind::Video)
        }),
    }
}

/// The media of stream `id`, `None` when the config has no such stream.
pub(crate) async fn stream_media(api: &ApiState, id: &str) -> Option<StreamMedia> {
    let effective = api.config().effective_state();
    effective.config.stream(id)?;
    let facade = Facade::new(Arc::clone(&effective));
    let out_target = facade.facet(id, Facet::Output);
    let in_target = facade.facet(id, Facet::Inputs);
    let running = api.runtime().get(&StreamId::new(&out_target)).is_some();

    let output = look(api, &out_target, None).await;
    let program = output.as_ref().map(|o| o.program);

    // The sampled stream of the input side: the same stream unless it is transcoded inline.
    let bus = if in_target == out_target {
        output.clone()
    } else {
        look(api, &in_target, program).await
    };
    let active = api
        .runtime()
        .active_input(&StreamId::new(&in_target))
        .map(|i| i.id);
    let input = match (&active, &bus) {
        (Some(active), Some(bus)) => api
            .hub()
            .analyzer(&in_target, Some(active))
            .ok()
            .flatten()
            .and_then(|h| probe(&h, program))
            .map(|p| {
                (
                    Side {
                        program: p.program,
                        facts: p.facts,
                        sample: Arc::clone(&bus.sample),
                        total_bps: p.total_bps,
                    },
                    bus.clone(),
                )
            }),
        _ => None,
    };

    let mut renditions = Vec::new();
    if let Some(inline) = facade.inline(id) {
        let sides =
            futures_util::future::join_all(inline.renditions.iter().enumerate().map(|(i, r)| {
                let primary = i == 0;
                let reuse = primary.then(|| output.clone()).flatten();
                async move {
                    match (primary, reuse) {
                        (true, side) => side,
                        _ => look(api, &r.stream, None).await,
                    }
                }
            }))
            .await;
        for (i, (r, side)) in inline.renditions.iter().zip(&sides).enumerate() {
            renditions.push(rendition_of(&r.id, i == 0, side.as_ref()));
        }
    }

    Some(compose(
        id,
        running,
        active,
        input.as_ref().map(|(i, b)| (i, b)),
        output.as_ref(),
        renditions,
    ))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::play::media_sample::{AudioSample, VideoSample};
    use std::collections::HashMap;

    fn stream(pid: u16, codec: Codec, language: Option<&str>, bps: u64) -> StreamFacts {
        StreamFacts {
            pid,
            codec,
            language: language.map(str::to_owned),
            bitrate_bps: bps,
            captions: 0,
        }
    }

    fn side(program: u16, streams: Vec<StreamFacts>, sample: Sample) -> Side {
        Side {
            program,
            facts: Facts {
                title: String::new(),
                provider: None,
                program,
                streams,
            },
            sample: Arc::new(sample),
            total_bps: 4_364_000,
        }
    }

    fn video_sample(w: u32, h: u32, fps: f64, progressive: bool) -> VideoSample {
        VideoSample {
            width: Some(w),
            height: Some(h),
            fps: Some(fps),
            progressive: Some(progressive),
            ..VideoSample::default()
        }
    }

    fn audio_sample(channels: u16, rate: u32) -> AudioSample {
        AudioSample {
            sample_rate: rate,
            channels,
            frame_samples: 1536,
            layer: None,
        }
    }

    /// The reference channel of a broadcast headend: MPEG-2 576i, two AC-3 tracks and DVB
    /// subtitles, the PIDs of a typical PMT, in an order that mixes the kinds.
    fn broadcast_input() -> Side {
        side(
            1,
            vec![
                stream(2672, Codec::Ac3, Some("fra"), 128_000),
                stream(2671, Codec::Mpeg2Video, None, 3_900_000),
                stream(2673, Codec::Ac3, Some("eng"), 192_000),
                stream(2677, Codec::DvbSubtitle, Some("fra"), 12_000),
            ],
            Sample {
                video: Some((2671, video_sample(1024, 576, 25.0, false))),
                audio: HashMap::from([
                    (2672, audio_sample(2, 48_000)),
                    (2673, audio_sample(6, 48_000)),
                ]),
                complete: true,
            },
        )
    }

    #[test]
    fn input_tracks_get_selector_ids_counted_per_kind_in_pmt_order() {
        let input = broadcast_input();
        let t = tracks_of(&input, &input, None);
        let ids: Vec<(&str, &str, u16)> = t
            .iter()
            .map(|t| (t.id.as_str(), t.codec.as_str(), t.pid))
            .collect();
        assert_eq!(
            ids,
            [
                ("v1", "mpeg2video", 2671),
                ("a1", "ac3", 2672),
                ("a2", "ac3", 2673),
                ("l1", "subtitle", 2677)
            ]
        );
        let v = &t[0];
        assert_eq!((v.width, v.height), (Some(1024), Some(576)));
        assert_eq!(v.fps, Some(25.0));
        assert_eq!(v.progressive, Some(false));
        assert_eq!(v.bitrate_bps, 3_900_000);
        assert_eq!(t[1].channels, Some(2));
        assert_eq!(t[1].sample_rate, Some(48_000));
        assert_eq!(t[1].language.as_deref(), Some("fra"));
        assert_eq!(t[2].channels, Some(6));
        // A subtitle track has no picture or audio properties.
        assert_eq!((t[3].width, t[3].channels), (None, None));
    }

    /// The same programme after a transcode: other PIDs, one more audio codec.
    fn transcoded_output() -> Side {
        side(
            1,
            vec![
                stream(256, Codec::H264, None, 4_057_000),
                stream(257, Codec::AacAdts, Some("fra"), 130_000),
                stream(258, Codec::AacAdts, Some("eng"), 130_000),
                stream(259, Codec::DvbSubtitle, Some("fra"), 12_000),
            ],
            Sample {
                video: Some((256, video_sample(1280, 720, 25.0, true))),
                audio: HashMap::from([
                    (257, audio_sample(2, 48_000)),
                    (258, audio_sample(2, 48_000)),
                ]),
                complete: true,
            },
        )
    }

    #[test]
    fn output_tracks_name_the_input_pid_where_it_differs() {
        let input = broadcast_input();
        let output = transcoded_output();
        let t = tracks_of(&output, &output, Some(&input));
        assert_eq!(t[0].codec, "h264");
        assert_eq!(t[0].pid, 256);
        assert_eq!(t[0].source_pid, Some(2671));
        assert_eq!(t[0].progressive, Some(true));
        assert_eq!(t[1].source_pid, Some(2672));
        assert_eq!(t[2].source_pid, Some(2673));
        assert_eq!(t[3].source_pid, Some(2677));
        // Without PID changes nothing is added.
        let same = tracks_of(&input, &input, Some(&input));
        assert!(same.iter().all(|t| t.source_pid.is_none()));
    }

    #[test]
    fn a_dropped_track_does_not_borrow_the_position_of_another() {
        // The output kept only the second audio track, on a new PID: by position it would be
        // the input's `a1`, so no source PID is claimed.
        let input = broadcast_input();
        let output = side(
            1,
            vec![
                stream(256, Codec::H264, None, 1),
                stream(257, Codec::AacAdts, Some("eng"), 1),
            ],
            Sample::default(),
        );
        let t = tracks_of(&output, &output, Some(&input));
        let audio = t.iter().find(|t| t.id == "a1").unwrap();
        assert_eq!(audio.source_pid, None);
        // One video on each side: they are the same track.
        assert_eq!(t[0].source_pid, Some(2671));
    }

    #[test]
    fn input_tracks_borrow_properties_by_pid_then_by_position() {
        // The input's PIDs are remapped on the sampled bus: counts per kind agree, so the
        // positions pair the tracks up.
        let bus = transcoded_output();
        let mut input = broadcast_input();
        input.sample = Arc::clone(&bus.sample);
        let t = tracks_of(&input, &bus, None);
        assert_eq!(t[0].width, Some(1280));
        assert_eq!(t[1].channels, Some(2));
        // With another number of audio tracks nothing is borrowed.
        let mut few = bus;
        few.facts.streams.retain(|s| s.pid != 258);
        let t = tracks_of(&input, &few, None);
        assert_eq!(t[0].width, Some(1280), "one video each");
        assert_eq!(t[1].channels, None);
        assert_eq!(t[2].channels, None);
    }

    #[test]
    fn closed_captions_and_mpeg_audio_layers_are_named() {
        let mut v = stream(0x100, Codec::H264, None, 0);
        v.captions = 0b10001;
        let a = stream(0x101, Codec::Mpeg1Audio, None, 0);
        let s = side(1, vec![v, a], Sample::default());
        let t = tracks_of(&s, &s, None);
        assert_eq!(t[0].captions, ["CC1", "CEA-708"]);
        assert_eq!(t[1].codec, "mp2");
        assert_eq!(t[1].id, "a1");
    }

    #[test]
    fn compose_leaves_the_input_empty_while_no_input_runs() {
        let output = transcoded_output();
        let m = compose("tv", true, None, None, Some(&output), Vec::new());
        assert!(m.running);
        assert!(m.input.tracks.is_empty());
        assert_eq!(m.input.input, None);
        assert_eq!(m.output.tracks.len(), 4);
        assert_eq!(m.output.program, Some(1));
        let off = compose("tv", false, None, None, None, Vec::new());
        assert!(off.output.tracks.is_empty() && !off.running);
    }

    #[test]
    fn a_rendition_is_one_compact_video_entry() {
        let sd = side(
            1,
            vec![
                stream(256, Codec::H264, None, 800_000),
                stream(257, Codec::AacAdts, None, 96_000),
            ],
            Sample {
                video: Some((256, video_sample(640, 360, 25.0, true))),
                ..Sample::default()
            },
        );
        let r = rendition_of("sd", false, Some(&sd));
        assert_eq!(r.id, "sd");
        assert!(!r.primary);
        let v = r.video.unwrap();
        assert_eq!(
            (v.id.as_str(), v.height, v.bitrate_bps),
            ("v1", Some(360), 800_000)
        );
        assert_eq!(rendition_of("hd", true, None).video, None);
    }
}
