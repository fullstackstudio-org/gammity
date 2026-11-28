//! A three-program MPTS: each program selected with `pnr` (alone, and combined with a filter
//! and a remap), and the default when `pnr` is absent.

use gammity_e2e::config::Transform;
use gammity_e2e::scenario::*;
use gammity_e2e::scenario_processing::{Channel, mpts_to_spts_channels, service_rename_is_live};
use gammity_e2e::verify::pids_of;
use gammity_ts::StreamKind;

const MPTS: &str = "mpts_3programs.ts";

/// Without `pnr` an MPTS input yields its first program (the output is always an SPTS).
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn udp_to_udp_mpts_without_pnr_gives_the_first_program() {
    let t = Transform {
        expect_pnr: Some(101),
        ..Transform::none()
    };
    udp_to_udp(MPTS, &t).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn file_to_http_program_101() {
    file_to_http(MPTS, &Transform::program(101)).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn file_to_http_program_102() {
    file_to_http(MPTS, &Transform::program(102)).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn file_to_http_program_103_audio_only() {
    file_to_http(MPTS, &Transform::program(103)).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn udp_to_udp_program_102() {
    udp_to_udp(MPTS, &Transform::program(102)).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn udp_to_http_program_101_without_audio() {
    let mut t = Transform::program(101);
    t.drop = pids_of(MPTS, Some(101), StreamKind::Audio);
    udp_to_http(MPTS, &t).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn http_to_udp_program_102_with_remapped_video() {
    let mut t = Transform::program(102);
    let video = pids_of(MPTS, Some(102), StreamKind::Video);
    t.remap = vec![(video[0], 0x200)];
    http_to_udp(MPTS, &t).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn srt_listener_to_udp_program_103() {
    srt_listener_to_udp(MPTS, &Transform::program(103)).await;
}

/// The looped MPTS file wraps with the PCR of the selected (non-first) program flagged and
/// without CC errors on any of its PIDs.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn file_loop_of_program_102_is_continuous() {
    file_loop_is_continuous(MPTS, &Transform::program(102)).await;
}

/// One MPTS source shared by three streams, each an SPTS with its own program number, tsid
/// and service name (`set_pnr`, `set_tsid`, `service.name`).
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn one_mpts_source_to_three_spts_with_set_pnr_tsid_and_service_name() {
    let channels: Vec<Channel> = [(101u16, 1u16), (102, 2), (103, 3)]
        .into_iter()
        .map(|(pnr, set_pnr)| Channel {
            pnr,
            set_pnr,
            tsid: 1000 + set_pnr,
            name: format!("Test Channel {set_pnr}"),
        })
        .collect();
    mpts_to_spts_channels(MPTS, &channels).await;
}

/// A hot reload that only renames the service is applied live: only the SDT version moves.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn service_rename_is_a_live_update() {
    let ch = Channel {
        pnr: 102,
        set_pnr: 7,
        tsid: 77,
        name: "Before".into(),
    };
    service_rename_is_live(MPTS, ch).await;
}
