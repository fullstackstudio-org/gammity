//! SRT interop with libsrt peers: ffmpeg and srt-live-transmit, in both connection modes.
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
