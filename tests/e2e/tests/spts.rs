//! Single-program streams through every input/output combination, each plain, with the audio
//! dropped, and with the video renumbered to PID 0x200 (checked in the PMT and on the wire).
//! The fixtures differ per path so every codec family is exercised somewhere.

use gammity_e2e::analyze::analyze;
use gammity_e2e::config::Transform;
use gammity_e2e::process::fixture;
use gammity_e2e::scenario::*;
use gammity_e2e::verify::pids_of;
use gammity_ts::StreamKind;

const H264: &str = "h264_aac_spts.ts";
const MPEG2: &str = "mpeg2_mp2_spts.ts";
const HEVC: &str = "hevc_ac3_spts.ts";

fn drop_audio(fx: &str) -> Transform {
    Transform::dropping(&pids_of(fx, None, StreamKind::Audio))
}

fn remap_video(fx: &str) -> Transform {
    let video = pids_of(fx, None, StreamKind::Video);
    assert_eq!(video.len(), 1, "fixture {fx} has one video stream");
    // 0x200 unless the fixture uses it for its PMT (the processor refuses a PID collision).
    let target = if analyze(&fixture(fx)).pmt_pids().contains(&0x200) {
        0x250
    } else {
        0x200
    };
    Transform::remapping(&[(video[0], target)])
}

/// Drop the audio and renumber the video in one go.
fn drop_audio_remap_video(fx: &str) -> Transform {
    let mut t = drop_audio(fx);
    t.remap = remap_video(fx).remap;
    t
}

macro_rules! scenarios {
    ($($name:ident: $run:ident($fx:expr, $transform:ident);)+) => {
        $(
            #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
            async fn $name() {
                $run($fx, &$transform($fx)).await;
            }
        )+
    };
}

fn plain(_fx: &str) -> Transform {
    Transform::none()
}

scenarios! {
    udp_to_udp_plain: udp_to_udp(H264, plain);
    udp_to_udp_drop_audio: udp_to_udp(H264, drop_audio);
    udp_to_udp_remap_video: udp_to_udp(H264, remap_video);
    udp_to_udp_drop_audio_and_remap_video: udp_to_udp(MPEG2, drop_audio_remap_video);

    udp_to_http_plain: udp_to_http(MPEG2, plain);
    udp_to_http_drop_audio: udp_to_http(MPEG2, drop_audio);
    udp_to_http_remap_video: udp_to_http(MPEG2, remap_video);

    udp_to_http_late_joiners_plain: udp_to_http_late_joiners(H264, plain);
    udp_to_http_late_joiners_remap_video: udp_to_http_late_joiners(MPEG2, remap_video);

    http_to_udp_plain: http_to_udp(HEVC, plain);
    http_to_udp_drop_audio: http_to_udp(HEVC, drop_audio);
    http_to_udp_remap_video: http_to_udp(HEVC, remap_video);
    http_to_udp_drop_audio_and_remap_video: http_to_udp(H264, drop_audio_remap_video);

    srt_listener_to_udp_plain: srt_listener_to_udp(H264, plain);
    srt_listener_to_udp_drop_audio: srt_listener_to_udp(MPEG2, drop_audio);
    srt_listener_to_udp_remap_video: srt_listener_to_udp(HEVC, remap_video);
    srt_caller_to_udp_plain: srt_caller_to_udp(H264, plain);
    srt_caller_to_udp_drop_audio: srt_caller_to_udp(HEVC, drop_audio);
    srt_caller_to_udp_remap_video: srt_caller_to_udp(MPEG2, remap_video);

    file_to_http_plain: file_to_http(H264, plain);
    file_to_http_drop_audio: file_to_http(HEVC, drop_audio);
    file_to_http_remap_video: file_to_http(MPEG2, remap_video);
    file_to_http_drop_audio_and_remap_video: file_to_http(H264, drop_audio_remap_video);
    file_to_udp_plain: file_to_udp(MPEG2, plain);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn file_loop_is_signalled_on_the_pcr_and_continuous() {
    file_loop_is_continuous(H264, &Transform::none()).await;
}
