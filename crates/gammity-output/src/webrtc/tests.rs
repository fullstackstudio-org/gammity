//! Unit tests of the registry and the GOP cache.

#![allow(clippy::unwrap_used)]

use super::*;

fn frame(track: u8, pts: i64, key: bool, idr: bool) -> Arc<Frame> {
    // One length-prefixed NAL unit: IDR (5) or non-IDR slice (1).
    let nal = if idr { 0x65 } else { 0x41 };
    Arc::new(Frame {
        track,
        pts,
        key,
        data: bytes::Bytes::from(vec![0, 0, 0, 2, nal, 0x88]),
    })
}

#[test]
fn the_gop_cache_starts_at_an_idr_picture() {
    let mut gop = GopCache::default();
    gop.push(&frame(0, 0, false, false), false);
    gop.push(&frame(1, 0, true, false), false);
    assert!(
        gop.frames.is_empty(),
        "nothing before the first IDR picture"
    );
    gop.push(&frame(0, 3600, true, true), true);
    gop.push(&frame(1, 3600, true, false), false);
    gop.push(&frame(0, 7200, false, false), false);
    assert_eq!(gop.frames.len(), 3);
    gop.push(&frame(0, 10800, true, true), true);
    assert_eq!(gop.frames.len(), 1, "a new IDR picture starts over");
    gop.clear();
    assert!(gop.frames.is_empty() && !gop.open);
}

#[test]
fn idr_detection_reads_every_nal_unit() {
    assert!(has_idr(&frame(0, 0, true, true).data));
    assert!(!has_idr(&frame(0, 0, true, false).data));
    // SPS, PPS, IDR.
    let au = [
        0, 0, 0, 2, 0x67, 1, 0, 0, 0, 2, 0x68, 1, 0, 0, 0, 2, 0x65, 1,
    ];
    assert!(has_idr(&au));
}

#[test]
fn paths_name_the_endpoint_the_sessions_and_the_short_form() {
    let registry = WebRtcRegistry::new();
    let reg = |base: &str, stream: &str| {
        registry.register(
            base,
            StreamId::new(stream),
            OutputId::new("w"),
            Arc::new(AtomicBool::new(true)),
            Arc::new(Notes::default()),
        )
    };
    let (_a, _ra) = reg("/webrtc/tv", "tv");
    let (_b, _rb) = reg("/live/tv/rt", "tv");
    let token = "0123456789abcdef0123456789abcdef";
    let endpoint = registry.lookup("/webrtc/tv/whep").unwrap();
    assert_eq!(endpoint.1, WhepResource::Endpoint);
    assert_eq!(endpoint.0.base, "/webrtc/tv");
    let session = registry
        .lookup(&format!("/webrtc/tv/whep/{token}"))
        .unwrap();
    assert_eq!(session.1, WhepResource::Session(token.to_owned()));
    // A token must look like one.
    assert!(registry.lookup("/webrtc/tv/whep/x").is_none());
    assert!(registry.lookup("/webrtc/tv/whep/").is_none());
    assert!(registry.lookup("/webrtc/tv").is_none());
    assert!(registry.lookup("/webrtc/other/whep").is_none());
    // The short form picks the lowest path of the stream.
    assert_eq!(registry.lookup("/whep/tv").unwrap().0.base, "/live/tv/rt");
    assert!(registry.lookup("/whep/none").is_none());
    assert!(registry.lookup("/whep/tv/x").is_none());
    // Without a server there is no endpoint for the player.
    assert!(registry.endpoint_of("tv").is_none());
    assert_eq!(registry.list().len(), 2);
}

#[test]
fn a_path_lives_as_long_as_its_newest_guard() {
    let registry = WebRtcRegistry::new();
    let reg = |output: &str| {
        registry.register(
            "/webrtc/tv",
            StreamId::new("tv"),
            OutputId::new(output),
            Arc::new(AtomicBool::new(true)),
            Arc::new(Notes::default()),
        )
    };
    let (old, _rx) = reg("a");
    let (new, _rx2) = reg("b");
    drop(old);
    assert_eq!(
        registry
            .lookup("/webrtc/tv/whep")
            .unwrap()
            .0
            .output
            .as_str(),
        "b"
    );
    drop(new);
    assert!(registry.lookup("/webrtc/tv/whep").is_none());
}

#[test]
fn the_factory_takes_the_path_and_refuses_bad_ones() {
    let cfg = |v: serde_json::Value| -> WebRtcOutput { serde_json::from_value(v).unwrap() };
    let make =
        |v| WebRtcOutputFactory::new("tv", &cfg(v), WebRtcRegistry::new(), SessionRegistry::new());
    assert_eq!(
        make(serde_json::json!({"id": "w"})).unwrap().base(),
        "/webrtc/tv"
    );
    assert_eq!(
        make(serde_json::json!({"id": "w", "path": "/rt/{id}/"}))
            .unwrap()
            .base(),
        "/rt/tv"
    );
    for bad in ["rt", "/a?b", "/", "/api/x"] {
        assert!(
            make(serde_json::json!({"id": "w", "path": bad})).is_err(),
            "{bad}"
        );
    }
}

#[test]
fn a_gop_starts_where_the_codec_says_a_decoder_can_start() {
    let unit = |nal: &[u8], key: bool| Frame {
        track: 0,
        pts: 0,
        key,
        data: bytes::Bytes::from(
            [&u32::try_from(nal.len()).unwrap().to_be_bytes()[..], nal].concat(),
        ),
    };
    // H.264: an IDR slice (5), not just the random access flag of the PES.
    assert!(starts_gop(
        Some(VideoCodec::H264),
        &unit(&[0x65, 0x88], true)
    ));
    assert!(!starts_gop(
        Some(VideoCodec::H264),
        &unit(&[0x41, 0x88], true)
    ));
    // H.265: IDR_W_RADL (19), CRA (21), but not TRAIL_R (1).
    assert!(starts_gop(
        Some(VideoCodec::H265),
        &unit(&[19 << 1, 1], true)
    ));
    assert!(starts_gop(
        Some(VideoCodec::H265),
        &unit(&[21 << 1, 1], true)
    ));
    assert!(!starts_gop(
        Some(VideoCodec::H265),
        &unit(&[1 << 1, 1], true)
    ));
    // AV1: the reader decided from the frame header.
    assert!(starts_gop(Some(VideoCodec::Av1), &unit(&[0x32, 0], true)));
    assert!(!starts_gop(Some(VideoCodec::Av1), &unit(&[0x32, 0], false)));
    // Audio never starts a GOP.
    let mut audio = unit(&[0x65], true);
    audio.track = 1;
    assert!(!starts_gop(Some(VideoCodec::H264), &audio));
}

#[test]
fn the_hevc_profile_comes_from_the_sps() {
    // x265 Main: NAL header 0x42 0x01, then 0x01 (vps id 0, one sub-layer, nesting), then
    // profile space 0, tier 0, profile_idc 1.
    assert_eq!(hevc_profile_idc(&[0x42, 0x01, 0x01, 0x01, 0x60]), Some(1));
    assert_eq!(hevc_profile_idc(&[0x42, 0x01, 0x01, 0x02, 0x20]), Some(2));
    assert_eq!(hevc_profile_idc(&[0x42, 0x01]), None);
}
