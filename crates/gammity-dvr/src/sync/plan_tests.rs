//! The plan of a mirror: what is missing, and where the tail starts.

use super::*;
use crate::RetentionConfig;
use crate::format::{Header, Record, extent_name};

const T0: i64 = 1_796_000_000_000;

/// An upstream extent `i` of 10 segments of 6 s: names, times and sequences in steps.
fn remote(i: i64, sealed: bool) -> RemoteExtent {
    let start = T0 + i * 60_000;
    let (day, name) = extent_name(start / 1000);
    RemoteExtent {
        day,
        name,
        start_ms: start,
        end_ms: start + 60_000,
        first_seq: 100 + i as u64 * 10,
        last_seq: 109 + i as u64 * 10,
        sealed,
        data_len: 10_000,
        index_len: 32 + 11 * 64,
        records: 10,
        sha256: sealed.then(|| "00".repeat(32)),
    }
}

/// A local extent covering records `from..=to` (0-9) of upstream extent `i`, named `name`.
fn local(i: i64, from: u64, to: u64, name: i64) -> ExtentInfo {
    let r = remote(i, true);
    let first = Record {
        sequence: r.first_seq + from,
        start_unix_ms: r.start_ms + from as i64 * 6000,
        start_pts: 0,
        duration_90k: 540_000,
        offset: 0,
        len: 1000,
        flags: 0,
    };
    let seal = Record::seal(
        (to - from + 1) as u32,
        (to - from + 1) * 1000,
        r.first_seq + to,
        r.start_ms + (to as i64 + 1) * 6000,
        0,
    );
    ExtentInfo::from_seal(name, &Header::new(1, first.start_unix_ms), &first, &seal)
}

fn name_of(i: i64) -> i64 {
    remote(i, true).name_secs().expect("name")
}

#[test]
fn an_empty_archive_needs_every_sealed_extent_before_the_tail() {
    let list: Vec<_> = (0..5).map(|i| remote(i, i < 4)).collect();
    let jobs = plan(&[], &list, None, Some(name_of(4)));
    let names: Vec<i64> = jobs
        .iter()
        .map(|j| match j {
            Job::Whole { name, .. } => *name,
            Job::Suffix { .. } => panic!("{j:?}"),
        })
        .collect();
    assert_eq!(names, (0..4).map(name_of).collect::<Vec<_>>());
    // The tail's extent and anything newer stay with the tail.
    assert_eq!(plan(&[], &list, None, Some(name_of(2))).len(), 2);
    // Older than what retention keeps: not copied.
    let keep = remote(1, true).end_ms;
    assert_eq!(plan(&[], &list, Some(keep), None).len(), 2);
    // Open extents are never planned.
    assert!(
        plan(&[], &[remote(9, false)], None, None).is_empty(),
        "an open extent belongs to the tail"
    );
}

#[test]
fn complete_extents_are_left_and_a_prefix_gets_its_suffix() {
    let list: Vec<_> = (0..3).map(|i| remote(i, true)).collect();
    // Extent 0 complete, extent 1 cut after record 3 (a crash of the mirror), 2 missing.
    let have = vec![local(0, 0, 9, name_of(0)), local(1, 0, 3, name_of(1))];
    let jobs = plan(&have, &list, None, None);
    assert_eq!(jobs.len(), 2, "{jobs:?}");
    match &jobs[0] {
        Job::Suffix {
            name,
            after_seq,
            prefix,
            have_bytes,
            ..
        } => {
            assert_eq!(*name, name_of(1));
            assert_eq!(*after_seq, Some(113));
            assert_eq!(*prefix, Some(name_of(1)));
            assert_eq!(*have_bytes, 4000);
            assert_eq!(jobs[0].bytes(), 6000);
        }
        j => panic!("{j:?}"),
    }
    assert!(matches!(&jobs[1], Job::Whole { name, .. } if *name == name_of(2)));

    // The prefix and a continuation of it: nothing missing; a continuation alone is no
    // prefix for the checksum.
    let have = vec![local(1, 0, 3, name_of(1)), local(1, 4, 9, name_of(1) + 24)];
    assert!(plan(&have, &list[1..2], None, None).is_empty());
    let have = vec![local(1, 0, 3, name_of(1)), local(1, 4, 6, name_of(1) + 24)];
    match &plan(&have, &list[1..2], None, None)[..] {
        [
            Job::Suffix {
                after_seq, prefix, ..
            },
        ] => {
            assert_eq!(*after_seq, Some(116));
            assert_eq!(*prefix, None);
        }
        j => panic!("{j:?}"),
    }
}

#[test]
fn foreign_data_and_taken_names_are_never_overwritten() {
    let list = vec![remote(0, true)];
    // Local data from another archive (other sequences) over the same time: skipped.
    let mut foreign = local(0, 0, 9, name_of(0) + 1);
    foreign.first_seq += 1_000_000;
    foreign.last_seq += 1_000_000;
    assert!(plan(&[foreign], &list, None, None).is_empty());
    // The name is taken by an unrelated, earlier extent: copied under another name.
    let mut early = local(0, 0, 0, name_of(0));
    early.start_ms -= 3_600_000;
    early.end_ms -= 3_600_000;
    early.first_seq = 1;
    early.last_seq = 1;
    match &plan(&[early], &list, None, None)[..] {
        [
            Job::Suffix {
                after_seq: None,
                prefix: None,
                ..
            },
        ] => {}
        j => panic!("{j:?}"),
    }
}

#[test]
fn neighbours_that_overlap_by_milliseconds_do_not_conflict() {
    let list = vec![remote(1, true)];
    // The previous extent ends 300 ms after this one starts (starts increase, ends need not).
    let mut prev = local(0, 0, 9, name_of(0));
    prev.end_ms += 300;
    assert!(matches!(
        &plan(&[prev], &list, None, None)[..],
        [Job::Whole { .. }]
    ));
}

#[test]
fn the_tail_starts_after_what_is_here() {
    let open = remote(5, false);
    assert_eq!(tail_start(&[], &open), TailStart::First);
    // Older extents do not matter.
    assert_eq!(
        tail_start(&[local(1, 0, 9, name_of(1))], &open),
        TailStart::First
    );
    // Part of the open extent is here (the mirror restarted): after its last sequence.
    let have = vec![local(4, 0, 9, name_of(4)), local(5, 0, 2, name_of(5))];
    assert_eq!(
        tail_start(&have, &open),
        TailStart::After {
            seq: Some(152),
            ms: open.start_ms
        }
    );
    // Data of another archive: after its end, whatever the sequences.
    let mut foreign = local(5, 0, 2, name_of(5));
    foreign.first_seq = 9_000_000;
    foreign.last_seq = 9_000_002;
    assert_eq!(
        tail_start(&[foreign], &open),
        TailStart::After {
            seq: None,
            ms: foreign.end_ms
        }
    );
}

#[test]
fn retention_limits_what_is_worth_copying() {
    let list: Vec<_> = (0..10).map(|i| remote(i, true)).collect();
    let now = remote(9, true).end_ms;
    let by_time = RetentionConfig {
        retention_ms: Some(3 * 60_000),
        max_size_bytes: None,
    };
    let k = keep_from(&list, &by_time, now).expect("cutoff");
    assert_eq!(k, now - 3 * 60_000 + 60_000);
    assert_eq!(plan(&[], &list, Some(k), None).len(), 2);
    // 90 % of 50 kB: four extents of 10 kB.
    let by_size = RetentionConfig {
        retention_ms: None,
        max_size_bytes: Some(50_000),
    };
    let k = keep_from(&list, &by_size, now);
    assert_eq!(plan(&[], &list, k, None).len(), 4);
    assert_eq!(keep_from(&list, &RetentionConfig::default(), now), None);
}
