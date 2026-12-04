//! Golden test of the webhook payloads (AD-43): the JSON that existing webhook exporters post
//! for each of the original event kinds must never change, whatever happens to the alert
//! pipeline behind them. Newer event kinds are not part of this table.

#![allow(clippy::unwrap_used)]

use gammity_api::monitoring::Event;
use gammity_config::model::WebhookEvent;
use serde_json::json;

/// 2026-11-28T11:34:56.789Z.
const AT_MS: u64 = 1_795_865_696_789;

/// The event of `kind` as the engine produces it: which optional fields it carries.
fn sample(kind: WebhookEvent) -> Event {
    use WebhookEvent as K;
    let mut e = Event::new(kind, "news");
    e.at_ms = AT_MS;
    match kind {
        K::InputSwitch => {
            e.input = Some("backup".into());
            e.from = Some("main".into());
            e.reason = Some("no data for 5 s".into());
        }
        K::InputDown | K::InputUp => {
            e.input = Some("main".into());
            e.reason = Some("input state changed".into());
        }
        K::AllFailed => e.reason = Some("every input failed".into()),
        K::StreamOnair => {}
        K::StreamOffair => e.reason = Some("no packets".into()),
        K::ErrorsHigh => {
            e.value = Some(42);
            e.reason = Some("42 continuity errors in the last minute (threshold 10)".into());
        }
        K::Tr101290P1 | K::Tr101290P2 | K::Tr101290P3 => {
            e.input = Some("main".into());
            e.value = Some(3);
            e.reason =
                Some("3 TR 101 290 priority 1 errors in the last minute (threshold 1)".into());
        }
        K::SessionStart => {
            e.session = Some(json!({
                "id": "1-2", "output": "play", "protocol": "http-ts",
                "user": "ann", "ip": "192.0.2.7", "started_at": "2026-11-28T11:34:56.789Z",
            }));
        }
        K::SessionEnd => {
            e.reason = Some("client_closed".into());
            e.session = Some(json!({ "id": "1-2", "bytes": 5, "duration_s": 12 }));
        }
        K::BlackStart
        | K::BlackEnd
        | K::FreezeStart
        | K::FreezeEnd
        | K::SilenceStart
        | K::SilenceEnd
        | K::LoudnessOutOfRange
        | K::LoudnessInRange => {
            e.input = Some("main".into());
            e.reason = Some("quality monitor".into());
        }
        // Newer, opt-in event kinds; they are not part of the golden table.
        K::RtmpPublishStart | K::RtmpPublishEnd | K::DvrDiskFull | K::DvrRecording => {}
        K::TranscoderDown | K::TranscoderUp | K::TranscoderSlow | K::GpuDegraded => {}
        K::LinkPeerRefused | K::ClusterControllerChanged | K::ClusterConfigOutOfSync => {}
        K::ClusterJobUnplaced | K::ClusterJobMoved | K::ClusterNodeDown => {}
        K::StandbyActive | K::StandbyPassive => {}
        K::InputStalled | K::MirrorDown | K::BufferUnderrun => {}
        K::SoftcamFailover | K::SoftcamRecovered => {
            e.input = Some("main".into());
            e.from = Some("oscam-a".into());
            e.reason = Some("softcam oscam-b took over: oscam-a gave no answer".into());
        }
        K::DvrSyncLag | K::TlsCertExpiring | K::ListenerFailed => {}
        K::AlignLost => e.reason = Some("behind: too_far_behind (2300 ms)".into()),
        K::AlignRestored => e.reason = Some("aligned with the group again".into()),
        K::AlignRetarget => {
            e.reason =
                Some("target 11000 ms -> 13500 ms (pause 2500 ms), requested by alice".into());
        }
        K::HookFailing | K::HookRecovered | K::ConfigChanged => {}
        K::RuleFiring | K::RuleResolved => {
            e.rule = Some("low-bitrate".into());
            e.severity = Some(gammity_config::model::AlertSeverity::Critical);
            e.value = Some(700);
            e.reason = Some("Input bit rate: 700 kbit/s is below 1500 kbit/s for 30 s".into());
        }
        K::HookQueueDropping | K::ProvisioningPending => {}
    }
    e
}

/// The event kinds that existed when the webhook exporter was introduced, with the exact
/// bytes posted for `sample(kind)` and host `edge1` (`@V@` stands for the crate version).
const GOLDEN: [(WebhookEvent, &str); 17] = [
    (
        WebhookEvent::StreamOnair,
        "{\"event\":\"stream_onair\",\"host\":\"edge1\",\"source\":\"gammity\",\"stream\":\"news\",\"time\":\"2026-11-28T11:34:56.789Z\",\"time_ms\":1795865696789,\"version\":\"@V@\"}",
    ),
    (
        WebhookEvent::StreamOffair,
        "{\"event\":\"stream_offair\",\"host\":\"edge1\",\"reason\":\"no packets\",\"source\":\"gammity\",\"stream\":\"news\",\"time\":\"2026-11-28T11:34:56.789Z\",\"time_ms\":1795865696789,\"version\":\"@V@\"}",
    ),
    (
        WebhookEvent::InputSwitch,
        "{\"event\":\"input_switch\",\"from\":\"main\",\"host\":\"edge1\",\"input\":\"backup\",\"reason\":\"no data for 5 s\",\"source\":\"gammity\",\"stream\":\"news\",\"time\":\"2026-11-28T11:34:56.789Z\",\"time_ms\":1795865696789,\"version\":\"@V@\"}",
    ),
    (
        WebhookEvent::InputDown,
        "{\"event\":\"input_down\",\"host\":\"edge1\",\"input\":\"main\",\"reason\":\"input state changed\",\"source\":\"gammity\",\"stream\":\"news\",\"time\":\"2026-11-28T11:34:56.789Z\",\"time_ms\":1795865696789,\"version\":\"@V@\"}",
    ),
    (
        WebhookEvent::InputUp,
        "{\"event\":\"input_up\",\"host\":\"edge1\",\"input\":\"main\",\"reason\":\"input state changed\",\"source\":\"gammity\",\"stream\":\"news\",\"time\":\"2026-11-28T11:34:56.789Z\",\"time_ms\":1795865696789,\"version\":\"@V@\"}",
    ),
    (
        WebhookEvent::AllFailed,
        "{\"event\":\"all_failed\",\"host\":\"edge1\",\"reason\":\"every input failed\",\"source\":\"gammity\",\"stream\":\"news\",\"time\":\"2026-11-28T11:34:56.789Z\",\"time_ms\":1795865696789,\"version\":\"@V@\"}",
    ),
    (
        WebhookEvent::ErrorsHigh,
        "{\"event\":\"errors_high\",\"host\":\"edge1\",\"reason\":\"42 continuity errors in the last minute (threshold 10)\",\"source\":\"gammity\",\"stream\":\"news\",\"time\":\"2026-11-28T11:34:56.789Z\",\"time_ms\":1795865696789,\"value\":42,\"version\":\"@V@\"}",
    ),
    (
        WebhookEvent::SessionStart,
        "{\"event\":\"session_start\",\"host\":\"edge1\",\"session\":{\"id\":\"1-2\",\"ip\":\"192.0.2.7\",\"output\":\"play\",\"protocol\":\"http-ts\",\"started_at\":\"2026-11-28T11:34:56.789Z\",\"user\":\"ann\"},\"source\":\"gammity\",\"stream\":\"news\",\"time\":\"2026-11-28T11:34:56.789Z\",\"time_ms\":1795865696789,\"version\":\"@V@\"}",
    ),
    (
        WebhookEvent::SessionEnd,
        "{\"event\":\"session_end\",\"host\":\"edge1\",\"reason\":\"client_closed\",\"session\":{\"bytes\":5,\"duration_s\":12,\"id\":\"1-2\"},\"source\":\"gammity\",\"stream\":\"news\",\"time\":\"2026-11-28T11:34:56.789Z\",\"time_ms\":1795865696789,\"version\":\"@V@\"}",
    ),
    (
        WebhookEvent::BlackStart,
        "{\"event\":\"black_start\",\"host\":\"edge1\",\"input\":\"main\",\"reason\":\"quality monitor\",\"source\":\"gammity\",\"stream\":\"news\",\"time\":\"2026-11-28T11:34:56.789Z\",\"time_ms\":1795865696789,\"version\":\"@V@\"}",
    ),
    (
        WebhookEvent::BlackEnd,
        "{\"event\":\"black_end\",\"host\":\"edge1\",\"input\":\"main\",\"reason\":\"quality monitor\",\"source\":\"gammity\",\"stream\":\"news\",\"time\":\"2026-11-28T11:34:56.789Z\",\"time_ms\":1795865696789,\"version\":\"@V@\"}",
    ),
    (
        WebhookEvent::FreezeStart,
        "{\"event\":\"freeze_start\",\"host\":\"edge1\",\"input\":\"main\",\"reason\":\"quality monitor\",\"source\":\"gammity\",\"stream\":\"news\",\"time\":\"2026-11-28T11:34:56.789Z\",\"time_ms\":1795865696789,\"version\":\"@V@\"}",
    ),
    (
        WebhookEvent::FreezeEnd,
        "{\"event\":\"freeze_end\",\"host\":\"edge1\",\"input\":\"main\",\"reason\":\"quality monitor\",\"source\":\"gammity\",\"stream\":\"news\",\"time\":\"2026-11-28T11:34:56.789Z\",\"time_ms\":1795865696789,\"version\":\"@V@\"}",
    ),
    (
        WebhookEvent::SilenceStart,
        "{\"event\":\"silence_start\",\"host\":\"edge1\",\"input\":\"main\",\"reason\":\"quality monitor\",\"source\":\"gammity\",\"stream\":\"news\",\"time\":\"2026-11-28T11:34:56.789Z\",\"time_ms\":1795865696789,\"version\":\"@V@\"}",
    ),
    (
        WebhookEvent::SilenceEnd,
        "{\"event\":\"silence_end\",\"host\":\"edge1\",\"input\":\"main\",\"reason\":\"quality monitor\",\"source\":\"gammity\",\"stream\":\"news\",\"time\":\"2026-11-28T11:34:56.789Z\",\"time_ms\":1795865696789,\"version\":\"@V@\"}",
    ),
    (
        WebhookEvent::LoudnessOutOfRange,
        "{\"event\":\"loudness_out_of_range\",\"host\":\"edge1\",\"input\":\"main\",\"reason\":\"quality monitor\",\"source\":\"gammity\",\"stream\":\"news\",\"time\":\"2026-11-28T11:34:56.789Z\",\"time_ms\":1795865696789,\"version\":\"@V@\"}",
    ),
    (
        WebhookEvent::LoudnessInRange,
        "{\"event\":\"loudness_in_range\",\"host\":\"edge1\",\"input\":\"main\",\"reason\":\"quality monitor\",\"source\":\"gammity\",\"stream\":\"news\",\"time\":\"2026-11-28T11:34:56.789Z\",\"time_ms\":1795865696789,\"version\":\"@V@\"}",
    ),
];

#[test]
fn webhook_payloads_of_the_original_events_are_byte_identical() {
    for (kind, expected) in GOLDEN {
        let posted = sample(kind).to_json(Some("edge1")).to_string();
        let expected = expected.replace("@V@", env!("CARGO_PKG_VERSION"));
        assert_eq!(posted, expected, "payload of {} changed", kind.as_str());
    }
}

#[test]
fn the_golden_table_covers_every_original_event() {
    let covered: Vec<WebhookEvent> = GOLDEN.iter().map(|(k, _)| *k).collect();
    for kind in WebhookEvent::ALL {
        if matches!(
            kind,
            WebhookEvent::RtmpPublishStart
                | WebhookEvent::RtmpPublishEnd
                | WebhookEvent::DvrDiskFull
                | WebhookEvent::DvrRecording
                | WebhookEvent::TranscoderDown
                | WebhookEvent::TranscoderUp
                | WebhookEvent::TranscoderSlow
                | WebhookEvent::GpuDegraded
                | WebhookEvent::LinkPeerRefused
                | WebhookEvent::ClusterControllerChanged
                | WebhookEvent::ClusterConfigOutOfSync
                | WebhookEvent::ClusterJobUnplaced
                | WebhookEvent::ClusterJobMoved
                | WebhookEvent::ClusterNodeDown
                | WebhookEvent::StandbyActive
                | WebhookEvent::StandbyPassive
                | WebhookEvent::InputStalled
                | WebhookEvent::MirrorDown
                | WebhookEvent::BufferUnderrun
                | WebhookEvent::SoftcamFailover
                | WebhookEvent::SoftcamRecovered
                | WebhookEvent::DvrSyncLag
                | WebhookEvent::TlsCertExpiring
                | WebhookEvent::ListenerFailed
                | WebhookEvent::AlignLost
                | WebhookEvent::AlignRestored
                | WebhookEvent::AlignRetarget
                | WebhookEvent::HookFailing
                | WebhookEvent::HookRecovered
                | WebhookEvent::ConfigChanged
                | WebhookEvent::RuleFiring
                | WebhookEvent::RuleResolved
                | WebhookEvent::HookQueueDropping
                | WebhookEvent::ProvisioningPending
                | WebhookEvent::Tr101290P1
                | WebhookEvent::Tr101290P2
                | WebhookEvent::Tr101290P3
        ) {
            continue;
        }
        assert!(covered.contains(&kind), "{} is not covered", kind.as_str());
    }
}

#[test]
fn the_payload_without_a_host_has_no_host_key() {
    let v = sample(WebhookEvent::InputSwitch).to_json(None);
    assert!(v.get("host").is_none());
    assert_eq!(v["source"], "gammity");
}

#[test]
#[ignore = "prints the golden table"]
fn print_table() {
    for (kind, _) in GOLDEN {
        println!("{:?}\t{}", kind, sample(kind).to_json(Some("edge1")));
    }
}

/// The alignment events (cluster alignment, Task 7), with the exact bytes posted: they are new,
/// and what a receiver reads of them must not change either.
#[test]
fn webhook_payloads_of_the_alignment_events_are_byte_identical() {
    const ALIGN: [(WebhookEvent, &str); 3] = [
        (
            WebhookEvent::AlignLost,
            "{\"event\":\"align_lost\",\"host\":\"edge1\",\"reason\":\"behind: too_far_behind (2300 ms)\",\"source\":\"gammity\",\"stream\":\"news\",\"time\":\"2026-11-28T11:34:56.789Z\",\"time_ms\":1795865696789,\"version\":\"@V@\"}",
        ),
        (
            WebhookEvent::AlignRestored,
            "{\"event\":\"align_restored\",\"host\":\"edge1\",\"reason\":\"aligned with the group again\",\"source\":\"gammity\",\"stream\":\"news\",\"time\":\"2026-11-28T11:34:56.789Z\",\"time_ms\":1795865696789,\"version\":\"@V@\"}",
        ),
        (
            WebhookEvent::AlignRetarget,
            "{\"event\":\"align_retarget\",\"host\":\"edge1\",\"reason\":\"target 11000 ms -> 13500 ms (pause 2500 ms), requested by alice\",\"source\":\"gammity\",\"stream\":\"news\",\"time\":\"2026-11-28T11:34:56.789Z\",\"time_ms\":1795865696789,\"version\":\"@V@\"}",
        ),
    ];
    for (kind, expected) in ALIGN {
        let posted = sample(kind).to_json(Some("edge1")).to_string();
        let expected = expected.replace("@V@", env!("CARGO_PKG_VERSION"));
        assert_eq!(posted, expected, "payload of {} changed", kind.as_str());
        // They go to every receiver that did not narrow its events, like the other alerts.
        assert!(!kind.opt_in(), "{}", kind.as_str());
    }
}
