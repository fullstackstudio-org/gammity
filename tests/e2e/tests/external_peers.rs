//! SRT interop with libsrt peers: ffmpeg and srt-live-transmit, in both connection modes,
//! for the SRT input and the SRT output.
//! Each test skips with a message when its tool is missing (`E2E_REQUIRE` makes that fatal).

use gammity_e2e::config::Transform;
use gammity_e2e::require_tool;
use gammity_e2e::scenario_external::*;

const H264: &str = "h264_aac_spts.ts";

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn ffmpeg_srt_caller_to_gammity_listener() {
    require_tool!("ffmpeg-srt");
    ffmpeg_caller_to_udp(H264, &Transform::none()).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn gammity_srt_caller_to_ffmpeg_listener() {
    require_tool!("ffmpeg-srt");
    ffmpeg_listener_to_udp(H264, &Transform::none()).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn srt_live_transmit_caller_to_gammity_listener() {
    require_tool!("srt-live-transmit");
    srt_live_transmit_to_udp(H264, &Transform::none(), true).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn gammity_srt_caller_to_srt_live_transmit_listener() {
    require_tool!("srt-live-transmit");
    srt_live_transmit_to_udp(H264, &Transform::none(), false).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn udp_to_gammity_srt_listener_output_to_ffmpeg_caller() {
    require_tool!("ffmpeg-srt");
    udp_to_srt_listener_ffmpeg(H264, &Transform::none()).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn file_to_gammity_srt_caller_output_to_ffmpeg_listener() {
    require_tool!("ffmpeg-srt");
    file_to_srt_caller_ffmpeg(H264, &Transform::none()).await;
}
