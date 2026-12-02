//! Per-stream JSON in Flussonic's shape, for middleware that polls Flussonic and has to work
//! against gammity unchanged (with `settings.dvr.flussonic_urls`, default on):
//!
//! | Path | Answer |
//! | --- | --- |
//! | `/{stream}/media_info.json` | the programme and its tracks: `title`, `program_id`, `provider`, `flow_type`, `stream_id`, `tracks[]` |
//! | `/{stream}/recording_status.json` | `{"{stream}": {"from": .., "to": ..}}` of the archive; `{"{stream}": {}}` without archive or data |
//!
//! `recording_status.json` of a stream with an archive is answered by the archive routes
//! ([`super::dvr`], file `StatusFlussonic`: same admission, same relayed and clustered ranges);
//! this module answers it for a stream without one, and `media_info.json` for every stream.
//! The gammity-shaped `/dvr/{stream}/recording_status.json` is unchanged.
//!
//! Only these two exact names match, for a stream id of the config's own pattern that exists
//! in the config, and the router tries them after every other play route ([`super::serve`]),
//! so nothing is shadowed. A request for any other path, an unknown stream or with
//! `flussonic_urls` off is not answered here (`None`).
//!
//! Access: the access gate of the session registry decides, as a probe (no session, no
//! connection slot): `media_info.json` with output id `media_info` and protocol `http_ts` (the
//! policy of the stream, so its play token works), `recording_status.json` with output id
//! `dvr` and protocol `hls` (the policy `streams[].dvr.play`, else the stream's), like the
//! archive itself. A refused client gets what a refused HLS client gets.
//!
//! `media_info.json` is built from the live analysis of the outgoing stream of the stream (for
//! an inline-transcoded stream the primary rendition, the one a viewer of the stream gets):
//! the PAT and PMT, the SDT, the bit rate per PID, and a cached sample of the media
//! ([`super::media_sample`]) for what those do not tell. A field gammity does not know is left
//! out, not invented; see `docs/api.md` for the mapping.

use std::net::SocketAddr;
use std::sync::Arc;

use axum::http::{HeaderMap, HeaderValue, Method, StatusCode, Uri, header};
use axum::response::{IntoResponse, Response};
use gammity_core::access::AccessProtocol;
use gammity_core::analyzer::PidSnapshot;
use gammity_core::{OutputId, StreamId};
use gammity_ts::psi::pmt::{Codec, StreamKind};
use serde_json::{Map, Value, json};

use super::PlayState;
use super::dvr::{flussonic_status_body, json_response, stream_id_ok};
use super::hls::{admit_probe, with_cors};
use super::media_sample::{AudioSample, SAMPLE_FOR, Sample, Targets, VideoSample};
use crate::ApiState;
use crate::auth::play_policy::DVR_OUTPUT;
use crate::inline_facade::{Facade, Facet};

/// The output id `media_info.json` is admitted with.
pub const MEDIA_INFO_OUTPUT: &str = "media_info";

/// A file of this module.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum File {
    MediaInfo,
    RecordingStatus,
}

/// Parses `/{stream}/media_info.json` and `/{stream}/recording_status.json`: exactly these two
/// names, directly below a stream id.
pub(super) fn parse(path: &str) -> Option<(&str, File)> {
    let rest = path.strip_prefix('/')?;
    let (stream, file) = rest.split_once('/')?;
    if !stream_id_ok(stream) {
        return None;
    }
    let file = match file {
        "media_info.json" => File::MediaInfo,
        "recording_status.json" => File::RecordingStatus,
        _ => return None,
    };
    // `/dvr/` is the archive prefix: the archive routes answer below it, never this module.
    (stream != "dvr").then_some((stream, file))
}

/// Serves `uri` if it is one of the Flussonic JSON files of a configured stream. `api` is the
/// API state when the router has one: `media_info.json` needs its analyzers.
pub(super) async fn serve(
    state: &PlayState,
    api: Option<&ApiState>,
    method: &Method,
    uri: &Uri,
    headers: &HeaderMap,
    peer: Option<SocketAddr>,
) -> Option<Response> {
    let (stream, file) = parse(uri.path())?;
    let config = api
        .map(ApiState::config)
        .or_else(|| state.dvr.as_ref().map(|d| d.config()))?;
    let effective = config.effective_state();
    if !effective.config.settings.dvr.flussonic_urls || effective.config.stream(stream).is_none() {
        return None;
    }
    let api = match file {
        File::MediaInfo => Some(api?),
        File::RecordingStatus => None,
    };
    Some(with_cors(
        state,
        answer(
            state, api, &effective, stream, file, method, uri, headers, peer,
        )
        .await,
    ))
}

#[allow(clippy::too_many_arguments)]
async fn answer(
    state: &PlayState,
    api: Option<&ApiState>,
    effective: &Arc<gammity_config::Effective>,
    stream: &str,
    file: File,
    method: &Method,
    uri: &Uri,
    headers: &HeaderMap,
    peer: Option<SocketAddr>,
) -> Response {
    if method == Method::OPTIONS {
        let mut r = StatusCode::NO_CONTENT.into_response();
        let h = r.headers_mut();
        h.insert(
            header::ACCESS_CONTROL_ALLOW_METHODS,
            HeaderValue::from_static("GET, HEAD, OPTIONS"),
        );
        h.insert(
            header::ACCESS_CONTROL_MAX_AGE,
            HeaderValue::from_static("86400"),
        );
        return r;
    }
    let head = method == Method::HEAD;
    if method != Method::GET && !head {
        let mut r = (StatusCode::METHOD_NOT_ALLOWED, "method not allowed\n").into_response();
        r.headers_mut().insert(
            header::ALLOW,
            HeaderValue::from_static("GET, HEAD, OPTIONS"),
        );
        return r;
    }
    let (output, protocol) = match file {
        File::MediaInfo => (MEDIA_INFO_OUTPUT, AccessProtocol::HttpTs),
        File::RecordingStatus => (DVR_OUTPUT, AccessProtocol::Hls),
    };
    // A probe: the answer opens no session and takes no connection slot.
    if let Err(refused) = admit_probe(
        state,
        uri,
        headers,
        peer,
        &StreamId::new(stream),
        &OutputId::new(output),
        protocol,
        true,
    )
    .await
    {
        return *refused;
    }
    match (file, api) {
        (File::RecordingStatus, _) => json_response(flussonic_status_body(stream, &[]), head),
        (File::MediaInfo, Some(api)) => media_info(state, api, effective, stream, head).await,
        (File::MediaInfo, None) => unavailable("no_media_info", head),
    }
}

/// `503` with a JSON reason: the stream is configured but has no media to describe yet.
fn unavailable(reason: &str, head: bool) -> Response {
    let mut r = json_response(json!({ "error": reason }).to_string(), head);
    *r.status_mut() = StatusCode::SERVICE_UNAVAILABLE;
    r.headers_mut()
        .insert(header::RETRY_AFTER, HeaderValue::from_static("1"));
    r
}

async fn media_info(
    state: &PlayState,
    api: &ApiState,
    effective: &Arc<gammity_config::Effective>,
    stream: &str,
    head: bool,
) -> Response {
    // The tracks viewers get: the primary rendition of an inline stream, never an internal id.
    let target = Facade::new(Arc::clone(effective)).facet(stream, Facet::Output);
    let Ok(Some(analyzer)) = api.hub().analyzer(&target, None) else {
        return unavailable("stream_not_running", head);
    };
    let Some(tree) = analyzer.psi_tree() else {
        return unavailable("no_media_info", head);
    };
    let Some(entry) = tree.psi.pmts.first() else {
        return unavailable("no_media_info", head);
    };
    let Some(publisher) = state.view.publisher(&StreamId::new(&target)) else {
        return unavailable("stream_not_running", head);
    };
    let facts = Facts::new(
        entry,
        tree.si.sdt_actual.as_ref(),
        effective
            .config
            .stream(stream)
            .and_then(|s| s.name.as_deref())
            .unwrap_or(stream),
        &analyzer.snapshot().pids,
    );
    let sample = api
        .media()
        .sample(
            &target,
            Targets::signature(&entry.pmt),
            &Targets::of(&entry.pmt),
            &publisher.bus,
            SAMPLE_FOR,
        )
        .await;
    json_response(render(&facts, &sample).to_string(), head)
}

/// One elementary stream the answer lists.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct StreamFacts {
    pub pid: u16,
    pub codec: Codec,
    /// ISO 639-2 code from the descriptors.
    pub language: Option<String>,
    /// Bit rate of the PID over the last window of the analyzer.
    pub bitrate_bps: u64,
    /// Closed captions seen in this (video) PID: bit 0..=3 CC1..CC4, bit 4 CEA-708.
    pub captions: u8,
}

/// What the PSI tables and the PID counters of the analyzer tell about the programme.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct Facts {
    pub title: String,
    pub provider: Option<String>,
    pub program: u16,
    /// Audio, video, DVB subtitle and teletext streams in PMT order.
    pub streams: Vec<StreamFacts>,
}

impl Facts {
    /// The facts of the programme of `entry` (its PMT). The title is the SDT service name of
    /// the programme, else `fallback`.
    pub(super) fn new(
        entry: &gammity_core::analyzer::psi::PmtEntry,
        sdt: Option<&gammity_ts::Sdt>,
        fallback: &str,
        pids: &[PidSnapshot],
    ) -> Self {
        let pmt = &entry.pmt;
        let service = sdt
            .and_then(|s| {
                s.services
                    .iter()
                    .find(|s| s.service_id == pmt.program_number)
            })
            .and_then(gammity_ts::SdtService::service_descriptor);
        let text = |s: String| {
            let s = s.trim().to_owned();
            (!s.is_empty()).then_some(s)
        };
        let streams = pmt
            .streams
            .iter()
            .filter(|s| !matches!(s.kind(), StreamKind::Data))
            .map(|s| {
                let counters = pids.iter().find(|p| p.pid == s.pid);
                StreamFacts {
                    pid: s.pid,
                    codec: s.codec(),
                    language: s
                        .language()
                        .map(|l| l.to_string())
                        .and_then(text)
                        .filter(|l| !l.contains('?')),
                    bitrate_bps: counters.map_or(0, |p| p.bitrate_bps),
                    captions: counters.map_or(0, |p| p.captions),
                }
            })
            .collect();
        Self {
            title: service
                .as_ref()
                .and_then(|d| text(d.service_name.decode()))
                .unwrap_or_else(|| fallback.to_owned()),
            provider: service.and_then(|d| text(d.provider_name.decode())),
            program: pmt.program_number,
            streams,
        }
    }
}

/// kbit/s, rounded.
fn kbps(bps: u64) -> u64 {
    (bps + 500) / 1000
}

/// The Flussonic name of a video codec.
fn video_codec(codec: Codec) -> &'static str {
    match codec {
        Codec::H264 => "h264",
        Codec::Hevc => "h265",
        Codec::Mpeg1Video => "mpeg1video",
        Codec::Mpeg2Video => "mpeg2video",
        _ => "mpeg4",
    }
}

/// The Flussonic name of an audio codec; `layer` is the MPEG audio layer when known.
pub(super) fn audio_codec(codec: Codec, layer: Option<u8>) -> &'static str {
    match codec {
        Codec::AacAdts | Codec::AacLatm => "aac",
        Codec::Ac3 => "ac3",
        Codec::Eac3 => "eac3",
        Codec::Dts => "dts",
        Codec::Opus => "opus",
        _ => match layer {
            Some(3) => "mp3",
            Some(1) => "mp1",
            _ => "mp2",
        },
    }
}

/// Two decimals, like `25.0` and `41.67`.
fn two_decimals(v: f64) -> Value {
    json!((v * 100.0).round() / 100.0)
}

pub(super) fn captions(bits: u8) -> Vec<&'static str> {
    ["CC1", "CC2", "CC3", "CC4", "CEA-708"]
        .into_iter()
        .enumerate()
        .filter(|(i, _)| bits & (1 << i) != 0)
        .map(|(_, n)| n)
        .collect()
}

fn audio_track(n: usize, s: &StreamFacts, a: Option<&AudioSample>) -> Value {
    let mut t = Map::new();
    t.insert("content".into(), json!("audio"));
    t.insert("track_id".into(), json!(format!("a{n}")));
    t.insert("bitrate".into(), json!(kbps(s.bitrate_bps)));
    t.insert(
        "codec".into(),
        json!(audio_codec(s.codec, a.and_then(|a| a.layer))),
    );
    if let Some(a) = a {
        t.insert("channels".into(), json!(a.channels));
        t.insert("sample_rate".into(), json!(a.sample_rate));
        if a.frame_samples > 0 {
            t.insert(
                "avg_fps".into(),
                two_decimals(f64::from(a.sample_rate) / f64::from(a.frame_samples)),
            );
        }
    }
    if let Some(l) = &s.language {
        t.insert("language".into(), json!(l));
    }
    Value::Object(t)
}

fn video_track(n: usize, s: &StreamFacts, v: Option<&VideoSample>) -> Value {
    let mut t = Map::new();
    t.insert("content".into(), json!("video"));
    t.insert("track_id".into(), json!(format!("v{n}")));
    t.insert("bitrate".into(), json!(kbps(s.bitrate_bps)));
    t.insert("codec".into(), json!(video_codec(s.codec)));
    // Flussonic always lists the key; the detected ones are named CC1..CC4 and CEA-708.
    t.insert("closed_captions".into(), json!(captions(s.captions)));
    let Some(v) = v else {
        return Value::Object(t);
    };
    let mut put = |key: &str, value: Option<Value>| {
        if let Some(value) = value {
            t.insert(key.into(), value);
        }
    };
    put("width", v.width.map(|w| json!(w)));
    put("height", v.height.map(|h| json!(h)));
    put("pixel_width", v.width.map(|w| json!(w)));
    put("pixel_height", v.height.map(|h| json!(h)));
    put("profile", v.profile.as_ref().map(|p| json!(p)));
    put("level", v.level.as_ref().map(|l| json!(l)));
    put("pix_fmt", v.pix_fmt.as_ref().map(|p| json!(p)));
    put("sar_width", v.sar.map(|s| json!(s.0)));
    put("sar_height", v.sar.map(|s| json!(s.1)));
    put("is_progressive", v.progressive.map(|p| json!(p)));
    put("num_refs_frames", v.num_ref_frames.map(|n| json!(n)));
    put("fps", v.fps.map(two_decimals));
    put("avg_fps", v.fps.map(two_decimals));
    put("last_gop", v.last_gop.map(|g| json!(g)));
    put("avg_gop", v.avg_gop.map(|g| json!(g)));
    put("bframes", v.bframes.map(|b| json!(b)));
    Value::Object(t)
}

/// A DVB subtitle (`l{n}`, content `application`, codec `subtitle`) or teletext (`t{n}`,
/// content `text`, codec `text`) track, as Flussonic names them.
fn text_track(id: &str, content: &str, codec: &str, s: &StreamFacts) -> Value {
    let mut t = Map::new();
    t.insert("content".into(), json!(content));
    t.insert("track_id".into(), json!(id));
    t.insert("bitrate".into(), json!(kbps(s.bitrate_bps)));
    t.insert("codec".into(), json!(codec));
    if let Some(l) = &s.language {
        t.insert("language".into(), json!(l));
    }
    Value::Object(t)
}

/// The `media_info.json` document. Tracks come as Flussonic lists them: audio, video, DVB
/// subtitles, teletext; each kind numbered from 1 in PMT order. Only the first video stream
/// carries what the media sample found.
pub(super) fn render(facts: &Facts, sample: &Sample) -> Value {
    let of_kind = |kind: StreamKind| {
        facts
            .streams
            .iter()
            .filter(move |s| s.codec.kind() == kind)
            .enumerate()
            .map(|(i, s)| (i + 1, s))
    };
    let mut tracks = Vec::new();
    for (n, s) in of_kind(StreamKind::Audio) {
        tracks.push(audio_track(n, s, sample.audio.get(&s.pid)));
    }
    for (n, s) in of_kind(StreamKind::Video) {
        let sampled = sample.video.as_ref().filter(|(pid, _)| *pid == s.pid);
        tracks.push(video_track(n, s, sampled.map(|(_, v)| v)));
    }
    for (n, s) in of_kind(StreamKind::Subtitle) {
        tracks.push(text_track(&format!("l{n}"), "application", "subtitle", s));
    }
    for (n, s) in of_kind(StreamKind::Teletext) {
        tracks.push(text_track(&format!("t{n}"), "text", "text", s));
    }
    let mut doc = Map::new();
    doc.insert("title".into(), json!(facts.title));
    doc.insert("program_id".into(), json!(facts.program));
    doc.insert("flow_type".into(), json!("stream"));
    doc.insert("tracks".into(), Value::Array(tracks));
    if let Some(p) = &facts.provider {
        doc.insert("provider".into(), json!(p));
    }
    doc.insert("stream_id".into(), json!(0));
    Value::Object(doc)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::HashMap;

    #[test]
    fn only_the_two_exact_names_below_a_stream_match() {
        assert_eq!(
            parse("/news1/media_info.json"),
            Some(("news1", File::MediaInfo))
        );
        assert_eq!(
            parse("/news-1_b/recording_status.json"),
            Some(("news-1_b", File::RecordingStatus))
        );
        for no in [
            "/media_info.json",
            "/news1/media_info.json/",
            "/news1/media_info.JSON",
            "/news1/media_info.json.gz",
            "/news1/media_info",
            "/news1/x/media_info.json",
            "//media_info.json",
            "/News1/media_info.json",
            "/-a/media_info.json",
            "/a~b/media_info.json",
            "/dvr/media_info.json",
            "/dvr/news1/media_info.json",
            "/play/news1",
            "/api/v1/media_info.json",
        ] {
            assert_eq!(parse(no), None, "{no}");
        }
        assert_eq!(parse(&format!("/{}/media_info.json", "a".repeat(65))), None);
    }

    fn stream(pid: u16, codec: Codec, language: Option<&str>, bps: u64) -> StreamFacts {
        StreamFacts {
            pid,
            codec,
            language: language.map(str::to_owned),
            bitrate_bps: bps,
            captions: 0,
        }
    }

    /// The facts and the sample of the captured answer, with made-up names; the PIDs are
    /// the ones the fixtures use.
    fn captured() -> (Facts, Sample) {
        let facts = Facts {
            title: "Channel One".to_owned(),
            provider: Some("Example Provider".to_owned()),
            program: 14010,
            streams: vec![
                stream(0x100, Codec::H264, None, 4_512_300),
                stream(0x101, Codec::AacAdts, Some("dut"), 133_400),
                stream(0x102, Codec::DvbSubtitle, Some("dut"), 120),
                stream(0x103, Codec::Teletext, Some("dut"), 0),
            ],
        };
        let sample = Sample {
            video: Some((
                0x100,
                VideoSample {
                    width: Some(1280),
                    height: Some(720),
                    profile: Some("Main".to_owned()),
                    level: Some("4.1".to_owned()),
                    pix_fmt: Some("yuv420p".to_owned()),
                    sar: Some((1, 1)),
                    progressive: Some(true),
                    num_ref_frames: Some(4),
                    fps: Some(25.0),
                    last_gop: Some(25),
                    avg_gop: Some(25),
                    bframes: Some(0),
                },
            )),
            audio: HashMap::from([(
                0x101,
                AudioSample {
                    sample_rate: 48000,
                    channels: 2,
                    // The captured answer says 41.67 frames a second: 1152 samples a frame.
                    frame_samples: 1152,
                    layer: None,
                },
            )]),
            complete: true,
        };
        (facts, sample)
    }

    /// The answer of a production Flussonic, as captured (names changed).
    fn reference() -> Value {
        json!({"title":"Channel One","program_id":14010,"flow_type":"stream","tracks":[
            {"content":"audio","track_id":"a1","avg_fps":41.67,"bitrate":133,"codec":"aac","channels":2,"sample_rate":48000,"language":"dut"},
            {"profile":"Main","level":"4.1","width":1280,"content":"video","height":720,"track_id":"v1","avg_fps":25.0,"bitrate":4512,"codec":"h264","last_gop":25,"avg_gop":25,"length_size":4,"is_progressive":true,"closed_captions":[],"fps":25.0,"pix_fmt":"yuv420p","num_refs_frames":4,"sar_width":1,"sar_height":1,"pixel_width":1280,"pixel_height":720,"bframes":0},
            {"content":"application","track_id":"l1","bitrate":0,"codec":"subtitle","language":"dut"},
            {"content":"text","track_id":"t1","bitrate":0,"codec":"text","language":"dut"}],
            "provider":"Example Provider","stream_id":0})
    }

    #[test]
    fn the_answer_has_the_shape_of_a_flussonic_answer() {
        let (facts, sample) = captured();
        let mut expected = reference();
        // `length_size` is the NAL length field of an MP4 sample: gammity serves MPEG-TS and
        // does not know it, so it is left out.
        expected["tracks"][1]
            .as_object_mut()
            .unwrap()
            .remove("length_size");
        assert_eq!(render(&facts, &sample), expected);
    }

    #[test]
    fn what_gammity_does_not_know_is_left_out() {
        let (facts, _) = captured();
        let v = render(&facts, &Sample::default());
        assert_eq!(v["title"], "Channel One");
        assert_eq!(v["program_id"], 14010);
        let tracks = v["tracks"].as_array().unwrap();
        assert_eq!(tracks.len(), 4);
        let audio = tracks[0].as_object().unwrap();
        for key in ["channels", "sample_rate", "avg_fps"] {
            assert!(!audio.contains_key(key), "{key}");
        }
        assert_eq!(audio["codec"], "aac");
        assert_eq!(audio["bitrate"], 133);
        let video = tracks[1].as_object().unwrap();
        for key in ["width", "height", "fps", "avg_fps", "last_gop", "profile"] {
            assert!(!video.contains_key(key), "{key}");
        }
        // The one key middleware may require is there, empty.
        assert_eq!(video["closed_captions"], json!([]));
        // Without an SDT provider the key is absent.
        let mut no_provider = facts;
        no_provider.provider = None;
        assert!(
            render(&no_provider, &Sample::default())
                .get("provider")
                .is_none()
        );
    }

    #[test]
    fn tracks_count_per_kind_in_pmt_order_like_the_track_selectors() {
        let facts = Facts {
            title: "x".to_owned(),
            provider: None,
            program: 1,
            streams: vec![
                stream(0x201, Codec::AacAdts, Some("eng"), 0),
                stream(0x200, Codec::Mpeg2Video, None, 0),
                stream(0x202, Codec::Ac3, Some("nld"), 0),
                stream(0x203, Codec::DvbSubtitle, None, 0),
                stream(0x204, Codec::Teletext, None, 0),
                stream(0x205, Codec::DvbSubtitle, Some("fra"), 0),
                stream(0x206, Codec::Mpeg2Audio, None, 0),
            ],
        };
        let v = render(&facts, &Sample::default());
        let ids: Vec<(&str, &str, &str)> = v["tracks"]
            .as_array()
            .unwrap()
            .iter()
            .map(|t| {
                (
                    t["track_id"].as_str().unwrap(),
                    t["content"].as_str().unwrap(),
                    t["codec"].as_str().unwrap(),
                )
            })
            .collect();
        assert_eq!(
            ids,
            [
                ("a1", "audio", "aac"),
                ("a2", "audio", "ac3"),
                ("a3", "audio", "mp2"),
                ("v1", "video", "mpeg2video"),
                ("l1", "application", "subtitle"),
                ("l2", "application", "subtitle"),
                ("t1", "text", "text"),
            ]
        );
        assert_eq!(v["tracks"][1]["language"], "nld");
    }

    #[test]
    fn closed_captions_are_named() {
        let mut s = stream(0x100, Codec::H264, None, 0);
        s.captions = 0b10001;
        let t = video_track(1, &s, None);
        assert_eq!(t["closed_captions"], json!(["CC1", "CEA-708"]));
    }

    #[test]
    fn bit_rates_round_to_kbit_per_second() {
        assert_eq!(kbps(4_512_300), 4512);
        assert_eq!(kbps(499), 0);
        assert_eq!(kbps(500), 1);
    }
}
