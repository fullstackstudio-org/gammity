//! SAT>IP adapters end to end on the in-process fake SAT>IP server: three streams from one
//! adapter over UDP and over TCP, EPG read from the adapter, and recovery from a lost session.

use gammity_e2e::scenario_satip;

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn three_streams_from_one_satip_adapter_over_udp() {
    scenario_satip::three_streams_from_a_satip_adapter("udp").await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn three_streams_from_one_satip_adapter_over_tcp() {
    scenario_satip::three_streams_from_a_satip_adapter("tcp").await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn an_eit_source_reads_the_epg_of_a_satip_adapter() {
    scenario_satip::eit_source_from_a_satip_adapter().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn the_adapter_recovers_from_a_lost_session() {
    scenario_satip::the_adapter_recovers_from_a_lost_session().await;
}
