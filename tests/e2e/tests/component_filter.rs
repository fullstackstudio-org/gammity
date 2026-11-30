//! Component filters on outputs (task 15L.13), checked with TSDuck: `scte35_spts.ts` (H.264 on
//! `0x100`, AAC on `0x101`, SCTE-35 on `0x1F4` with a `CUEI` registration, PMT `0x1000`) looped
//! into the real binary with three UDP outputs: one without a filter, one that drops SCTE-35
//! and one that keeps only the video.

use gammity_e2e::capture::UdpCapture;
use gammity_e2e::process::{Gammity, fixture_path};
use gammity_e2e::require_tool;
use gammity_e2e::tools::{tsp_analyze, tsp_continuity, tsp_tables};
use serde_json::json;

/// About one pass of the 12 s fixture.
const ONE_LOOP: usize = 410_404;

fn pmt_version(tables: &str) -> Option<String> {
    // TSDuck: "Version: 25, sections: 1, ..." under the "* PMT" heading.
    tables
        .lines()
        .find_map(|l| l.trim().strip_prefix("Version:"))
        .map(|v| v.trim().chars().take_while(char::is_ascii_digit).collect())
}

fn has_pid(analyze: &str, pid: &str) -> bool {
    analyze
        .lines()
        .any(|l| l.contains("PID:") && l.contains(pid))
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn filtered_outputs_lose_their_components_and_keep_a_valid_psi() {
    require_tool!("tsp");
    let plain = UdpCapture::start().await;
    let no_ads = UdpCapture::start().await;
    let video = UdpCapture::start().await;
    let mut g = Gammity::start(json!([{
        "id": "s1",
        "inputs": [{ "type": "file", "id": "in", "path": fixture_path("scte35_spts.ts"), "loop": true }],
        "outputs": [
            { "type": "udp", "id": "plain", "address": "127.0.0.1", "port": plain.port },
            { "type": "udp", "id": "no_ads", "address": "127.0.0.1", "port": no_ads.port,
              "filter": { "drop": ["scte35"] } },
            { "type": "udp", "id": "video", "address": "127.0.0.1", "port": video.port,
              "filter": { "keep": ["video"] } }
        ]
    }]));
    let plain_cap = plain.collect(ONE_LOOP, &mut g).await;
    let no_ads_cap = no_ads.collect(ONE_LOOP, &mut g).await;
    let video_cap = video.collect(ONE_LOOP / 2, &mut g).await;

    // Without a filter: SCTE-35 and its registration are there.
    let plain_pmt = tsp_tables(&plain_cap.path(), 0x1000);
    assert!(plain_pmt.contains("type 0x86"), "{plain_pmt}");
    assert!(plain_pmt.contains("CUEI"), "{plain_pmt}");

    // Dropped SCTE-35: no stream type 0x86, no CUEI, no PID 0x1F4; a new PMT version with a
    // valid CRC (TSDuck parses it), no continuity errors.
    let pmt = tsp_tables(&no_ads_cap.path(), 0x1000);
    assert!(pmt.contains("PMT"), "{pmt}");
    assert!(!pmt.contains("type 0x86"), "{pmt}");
    assert!(!pmt.contains("CUEI"), "{pmt}");
    assert!(
        pmt.contains("PID: 0x0100") && pmt.contains("PID: 0x0101"),
        "{pmt}"
    );
    assert_ne!(
        pmt_version(&pmt),
        pmt_version(&plain_pmt),
        "{pmt}\n{plain_pmt}"
    );
    let analyze = tsp_analyze(&no_ads_cap.path());
    assert!(!has_pid(&analyze, "0x01F4"), "{analyze}");
    assert!(has_pid(&analyze, "0x0101"), "{analyze}");
    let cc = tsp_continuity(&no_ads_cap.path());
    assert!(cc.is_empty(), "{cc:?}");

    // Only the video: no audio, no SDT, the PMT lists one stream.
    let pmt = tsp_tables(&video_cap.path(), 0x1000);
    assert!(
        pmt.contains("PID: 0x0100") && !pmt.contains("PID: 0x0101"),
        "{pmt}"
    );
    let analyze = tsp_analyze(&video_cap.path());
    assert!(!has_pid(&analyze, "0x0101"), "{analyze}");
    assert!(!has_pid(&analyze, "0x0011"), "{analyze}");
    assert!(has_pid(&analyze, "0x0100"), "{analyze}");
    g.assert_alive();
}
