//! Multiplexes: five SPTS file streams into one CBR MPTS on UDP and HTTP-TS, checked with our
//! parsers and TSDuck, with a service removed and added again by hot reload.

use gammity_e2e::scenario_mux::five_spts_to_one_mpts;

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn five_spts_streams_make_one_clean_mpts_with_live_service_changes() {
    five_spts_to_one_mpts().await;
}
