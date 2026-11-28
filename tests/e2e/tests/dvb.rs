//! DVB adapters end to end on the fake backend (`GAMMITY_DVB_BACKEND=fake:<scenario>`): one
//! adapter feeding three streams by program number, a retune from the config file that
//! restarts no stream, redundancy between a tuner and a UDP input, and EPG read from the
//! transponder of an adapter.

use gammity_e2e::scenario_dvb;

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn one_adapter_three_streams_by_program_number() {
    scenario_dvb::three_streams_from_one_adapter().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_retune_from_the_config_restarts_no_stream() {
    scenario_dvb::retune_does_not_restart_streams().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn dvb_and_udp_inputs_fail_over_on_lock_loss_and_return() {
    scenario_dvb::dvb_and_udp_redundancy().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn an_eit_source_reads_the_epg_of_an_adapter() {
    scenario_dvb::eit_source_from_adapter().await;
}
