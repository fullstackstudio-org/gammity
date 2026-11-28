//! EIT generated from an XMLTV source, read back over HTTP-TS (task 4.2), and EPG read from
//! the EIT of a stream's input (task 4.4).

use gammity_e2e::scenario_eit_source::eit_source_from_signal;
use gammity_e2e::scenario_epg::xmltv_to_eit;
use gammity_e2e::scenario_epg_export::export_eit_and_xmltv;

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn xmltv_source_becomes_eit_on_a_file_stream() {
    xmltv_to_eit("h264_aac_spts.ts").await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn eit_source_reads_three_services_from_an_mpts() {
    eit_source_from_signal("mpts_3programs.ts").await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn eit_and_xmltv_are_exported_as_one_validated_xmltv_file_and_url() {
    export_eit_and_xmltv("mpts_3programs.ts").await;
}
