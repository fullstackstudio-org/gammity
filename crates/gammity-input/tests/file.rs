//! File source: PCR pacing and looping.

#![allow(clippy::unwrap_used, clippy::needless_pass_by_value)]

mod common;

use std::time::Duration;

use common::{collect, fixture, pcr_span, registry, subscribe};
use gammity_config::model::FileInput;
use gammity_input::FileFactory;
use gammity_ts::packet::TsPacket;

fn fixture_path() -> String {
    format!(
        "{}/../../tests/fixtures/h264_aac_spts.ts",
        env!("CARGO_MANIFEST_DIR")
    )
}

fn file_input(looped: bool) -> FileInput {
    serde_json::from_value(serde_json::json!({
        "id": "f", "path": fixture_path(), "loop": looped,
    }))
    .unwrap()
}

#[tokio::test(flavor = "multi_thread")]
async fn plays_in_real_time_byte_identical() {
    let want = fixture();
    let duration = pcr_span(&want);
    assert!(
        duration > Duration::from_millis(1000),
        "fixture too short to test pacing: {duration:?}"
    );

    let factory = FileFactory::new(&file_input(false)).unwrap();
    let registry = registry();
    let mut sub = subscribe(&registry, factory);
    let (got, first, last) = collect(&mut sub, want.len(), duration + Duration::from_secs(5)).await;
    assert!(got == want, "played bytes differ from the file");

    let played = last.unwrap().duration_since(first.unwrap());
    let diff = played.abs_diff(duration);
    assert!(
        diff < Duration::from_millis(300),
        "played {played:?}, PCR duration {duration:?}"
    );
}

/// Plays `name` through two passes and checks the wrap: same data, a discontinuity flag on the
/// first PCR packet of every PCR PID, and counters that keep counting on every PID.
async fn check_loop(name: &str) {
    let path = format!("{}/../../tests/fixtures/{name}", env!("CARGO_MANIFEST_DIR"));
    let want = std::fs::read(&path).unwrap();
    let input: FileInput =
        serde_json::from_value(serde_json::json!({ "id": "f", "path": path, "loop": true }))
            .unwrap();
    let factory = FileFactory::new(&input).unwrap();
    let stats = factory.stats();
    let registry = registry();
    let mut sub = subscribe(&registry, factory);

    let total = want.len() * 2;
    let timeout = pcr_span(&want) * 3 + Duration::from_secs(5);
    let (got, _, _) = collect(&mut sub, total, timeout).await;
    assert_eq!(got.len(), total);
    assert!(got[..want.len()] == want[..], "first pass differs");
    assert!(stats.loops.get() >= 1);

    let packets = |d: &[u8]| -> Vec<[u8; 188]> { d.as_chunks::<188>().0.to_vec() };
    let first = packets(&got[..want.len()]);
    let second = packets(&got[want.len()..]);

    // Same data apart from the continuity counter and the discontinuity flag.
    for (i, (a, b)) in first.iter().zip(&second).enumerate() {
        let (mut a, mut b) = (*a, *b);
        a[3] &= 0xF0;
        b[3] &= 0xF0;
        if TsPacket::new(&a).pcr().is_some() {
            a[5] &= 0x7F;
            b[5] &= 0x7F;
        }
        assert!(a == b, "packet {i} differs beyond CC/discontinuity");
    }

    // Every PCR PID has exactly its first PCR packet flagged in the second pass.
    let mut pcr_pids = std::collections::BTreeSet::new();
    for raw in &first {
        let p = TsPacket::new(raw);
        if p.pcr().is_some() {
            pcr_pids.insert(p.pid());
        }
    }
    let mut seen = std::collections::BTreeSet::new();
    for raw in &second {
        let p = TsPacket::new(raw);
        if p.pcr().is_some() {
            assert_eq!(
                p.discontinuity(),
                seen.insert(p.pid()),
                "pid {:#x}: only its first PCR packet is flagged",
                p.pid()
            );
        } else {
            assert!(!p.discontinuity());
        }
    }
    assert_eq!(seen, pcr_pids);

    // Continuity over both passes, per PID: payload packets count on, others repeat.
    let mut last: std::collections::HashMap<u16, u8> = std::collections::HashMap::new();
    for (i, raw) in first.iter().chain(&second).enumerate() {
        let p = TsPacket::new(raw);
        if p.pid() == 0x1FFF {
            continue;
        }
        if let Some(prev) = last.insert(p.pid(), p.cc()) {
            let want_cc = if p.has_payload() {
                (prev + 1) & 0xF
            } else {
                prev
            };
            assert!(
                p.cc() == want_cc || p.cc() == prev,
                "packet {i} pid {:#x}: cc {} after {prev}",
                p.pid(),
                p.cc()
            );
        }
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn loop_restarts_and_marks_the_discontinuity() {
    check_loop("h264_aac_spts.ts").await;
}

#[tokio::test(flavor = "multi_thread")]
async fn loop_of_an_mpts_flags_every_pcr_pid_and_keeps_counters_continuous() {
    check_loop("mpts_3programs.ts").await;
}

#[tokio::test(flavor = "multi_thread")]
async fn missing_file_is_reported_as_failure() {
    let mut input = file_input(false);
    input.path = "/nonexistent/gammity-test.ts".into();
    let factory = FileFactory::new(&input).unwrap();
    let registry = registry();
    let sub = subscribe(&registry, factory);

    let mut status = sub.status();
    let failed = tokio::time::timeout(Duration::from_secs(5), async {
        loop {
            if matches!(
                *status.borrow_and_update(),
                gammity_core::SourceStatus::Failed { .. }
            ) {
                return;
            }
            status.changed().await.unwrap();
        }
    })
    .await;
    assert!(failed.is_ok(), "status never became Failed");
}
