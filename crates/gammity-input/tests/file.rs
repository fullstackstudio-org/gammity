//! File source: PCR pacing and looping.

#![allow(clippy::unwrap_used, clippy::needless_pass_by_value)]

mod common;

use std::time::Duration;

use common::{collect, fixture, pcr_span, registry, subscribe};
use gammity_config::model::FileInput;
use gammity_input::FileFactory;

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

#[tokio::test(flavor = "multi_thread")]
async fn loop_restarts_and_marks_the_discontinuity() {
    let want = fixture();
    let factory = FileFactory::new(&file_input(true)).unwrap();
    let stats = factory.stats();
    let registry = registry();
    let mut sub = subscribe(&registry, factory);

    let total = want.len() * 2;
    let timeout = pcr_span(&want) * 3 + Duration::from_secs(5);
    let (got, _, _) = collect(&mut sub, total, timeout).await;
    assert_eq!(got.len(), total);
    assert!(got[..want.len()] == want[..], "first pass differs");
    assert!(stats.loops.get() >= 1);

    // The second pass is the same data, except that the discontinuity indicator is set on the
    // first PCR packet.
    let second = &got[want.len()..];
    let diffs: Vec<usize> = (0..want.len()).filter(|&i| second[i] != want[i]).collect();
    assert_eq!(diffs.len(), 1, "unexpected differences at {diffs:?}");
    let i = diffs[0];
    assert_eq!(i % 188, 5, "the flags byte of the adaptation field changes");
    assert_eq!(
        second[i] ^ want[i],
        0x80,
        "only the discontinuity bit differs"
    );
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
