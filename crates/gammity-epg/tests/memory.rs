//! Acceptance criterion of task 4.1: a ~50 MiB XMLTV file is processed with less than 80 MiB
//! of extra peak memory.
//!
//! The fixture is generated at run time (nothing big is committed). The peak is measured on
//! Linux as the growth of the resident set high-water mark (`VmHWM`, reset through
//! `/proc/self/clear_refs`) over the resident set before loading; on other systems the test
//! only checks the result. This file holds a single test on purpose: the measurement is
//! per process, so no other test may allocate while it runs.

#![allow(clippy::unwrap_used, clippy::expect_used)]

mod support;

use std::io::{BufWriter, Write};
use std::sync::Arc;
use std::sync::atomic::AtomicBool;
use std::time::Duration;

use gammity_epg::source::{self, LoadSpec, Loaded, Location};
use gammity_epg::{Demand, Limits, SourceIdMap};
use support::{TempDir, now, xmltv_time};

const CHANNELS: usize = 400;
const DAYS: i64 = 14;
const TARGET_BYTES: u64 = 50 * 1024 * 1024;

/// Writes a guide of about `TARGET_BYTES`, streaming (the generator itself holds no document).
/// Returns the size and the number of programmes.
fn generate(path: &std::path::Path, start: i64) -> (u64, usize) {
    let mut out = BufWriter::new(std::fs::File::create(path).unwrap());
    writeln!(out, "<?xml version=\"1.0\" encoding=\"UTF-8\"?>\n<tv>").unwrap();
    for c in 0..CHANNELS {
        writeln!(
            out,
            "<channel id=\"ch{c}.example\"><display-name lang=\"nl\">Channel {c}</display-name>\
             <icon src=\"http://img.example/{c}.png\"/></channel>"
        )
        .unwrap();
    }
    // Pick the programme length so that CHANNELS * DAYS days of programmes come to about the
    // target size (a programme is roughly 435 bytes).
    let per_programme = 435u64;
    let total = usize::try_from(TARGET_BYTES / per_programme).unwrap();
    let per_channel = total / CHANNELS;
    let span = DAYS * 86_400;
    let length = span / i64::try_from(per_channel).unwrap();
    let mut count = 0;
    for c in 0..CHANNELS {
        for i in 0..per_channel {
            let s = start + i64::try_from(i).unwrap() * length;
            writeln!(
                out,
                "<programme start=\"{}\" stop=\"{}\" channel=\"ch{c}.example\">\
                 <title lang=\"nl\">Programme {i} of channel {c}</title>\
                 <sub-title lang=\"nl\">Episode {i}</sub-title>\
                 <desc lang=\"nl\">A description of programme {i} on channel {c} that is long \
                 enough to look like a real guide entry, with a few words more.</desc>\
                 <category lang=\"nl\">Series</category>\
                 <rating system=\"kijkwijzer\"><value>12</value></rating></programme>",
                xmltv_time(s),
                xmltv_time(s + length),
            )
            .unwrap();
            count += 1;
        }
    }
    writeln!(out, "</tv>").unwrap();
    out.flush().unwrap();
    drop(out);
    (std::fs::metadata(path).unwrap().len(), count)
}

#[cfg(target_os = "linux")]
mod rss {
    /// A `kB` value of `/proc/self/status`, in bytes.
    fn status_kib(key: &str) -> u64 {
        let status = std::fs::read_to_string("/proc/self/status").unwrap();
        let line = status.lines().find(|l| l.starts_with(key)).unwrap();
        let kib: u64 = line
            .split_whitespace()
            .nth(1)
            .and_then(|v| v.parse().ok())
            .unwrap();
        kib * 1024
    }

    pub fn current() -> u64 {
        status_kib("VmRSS:")
    }

    pub fn peak() -> u64 {
        status_kib("VmHWM:")
    }

    /// Resets the high-water mark to the current resident set.
    pub fn reset_peak() {
        std::fs::write("/proc/self/clear_refs", "5").unwrap();
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_50_mib_guide_loads_within_80_mib_of_extra_peak_memory() {
    let dir = TempDir::new("mem");
    let path = dir.file("big.xml");
    let n = now();
    let (size, programmes) = generate(&path, n - 86_400);
    println!("fixture: {size} bytes, {programmes} programmes, {CHANNELS} channels");
    assert!(size > 45 * 1024 * 1024, "fixture is too small: {size}");

    // The streams of a realistic setup use a few dozen channels, three days each.
    let mut demand = Demand::default();
    for c in 0..40 {
        demand.channels.insert(format!("ch{c}.example"), 3);
    }
    let spec = LoadSpec {
        location: Location::Path(path.clone()),
        timezone: None,
        timeout: Duration::from_secs(30),
        id_map: SourceIdMap::default(),
        limits: Limits::default(),
    };
    let client = source::build_client(spec.timeout).unwrap();

    #[cfg(target_os = "linux")]
    let (baseline, started) = {
        rss::reset_peak();
        (rss::current(), std::time::Instant::now())
    };
    #[cfg(not(target_os = "linux"))]
    let started = std::time::Instant::now();

    let loaded = source::load(
        &client,
        &spec,
        None,
        n,
        Arc::new(demand),
        Arc::new(AtomicBool::new(false)),
    )
    .await
    .unwrap();
    let elapsed = started.elapsed();

    let Loaded::Data { data, warnings, .. } = loaded else {
        panic!("expected data");
    };
    assert!(warnings.is_empty(), "{warnings:?}");
    assert_eq!(data.channel_count(), CHANNELS);
    // 40 channels, 3 days (plus the part of the running programme) out of a 14 day file.
    let expected_per_channel = programmes / CHANNELS * 3 / 14;
    let events = data.event_count();
    assert!(
        events > 40 * expected_per_channel * 9 / 10 && events < 40 * expected_per_channel * 11 / 10,
        "{events} events kept, expected about {}",
        40 * expected_per_channel
    );
    let kept = data.channel("ch0.example").unwrap();
    assert!(
        kept.programmes.windows(2).all(|w| w[0].stop <= w[1].start),
        "programmes are sorted and do not overlap"
    );

    #[cfg(target_os = "linux")]
    {
        let extra = rss::peak().saturating_sub(baseline);
        println!(
            "extra peak memory: {} MiB (kept {events} events, parse took {elapsed:?})",
            extra / (1024 * 1024)
        );
        assert!(
            extra < 80 * 1024 * 1024,
            "extra peak memory {} MiB is not below 80 MiB",
            extra / (1024 * 1024)
        );
    }
    #[cfg(not(target_os = "linux"))]
    println!("kept {events} events, parse took {elapsed:?}; RSS is only measured on Linux");

    // For information only: the worst case, where an export wants every channel for the whole
    // file, so everything in it is kept.
    drop(data);
    let everything = Demand {
        all_days: Some(14),
        channels: std::collections::BTreeMap::new(),
        ..Demand::default()
    };
    #[cfg(target_os = "linux")]
    let before = {
        rss::reset_peak();
        rss::current()
    };
    let Loaded::Data { data, .. } = source::load(
        &client,
        &spec,
        None,
        n,
        Arc::new(everything),
        Arc::new(AtomicBool::new(false)),
    )
    .await
    .unwrap() else {
        panic!("expected data");
    };
    #[cfg(target_os = "linux")]
    println!(
        "worst case (everything kept, {} events): extra peak {} MiB, extra resident after {} MiB",
        data.event_count(),
        rss::peak().saturating_sub(before) / (1024 * 1024),
        rss::current().saturating_sub(before) / (1024 * 1024)
    );
    assert!(data.event_count() > programmes * 9 / 10);
}
