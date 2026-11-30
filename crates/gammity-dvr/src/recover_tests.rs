use std::fs;
use std::path::Path;
use std::sync::Arc;

use proptest::prelude::*;
use sha2::{Digest, Sha256};

use super::*;
use crate::extent::{ExtentWriter, RecordInput, SKIP_SYNC, extent_paths};
use crate::format::{FORMAT_VERSION, HEADER_LEN, Header, RECORD_LEN, Record, flags};
use crate::index::{ArchiveShared, ExtentInfo, read, read_index};
use crate::reader::ArchiveReader;
use crate::testing::{TempDir, load_shared, segment};
use crate::writer::{ArchiveWriter, WriterConfig};

const T0: i64 = 1_796_000_000_000;

fn no_sync() {
    SKIP_SYNC.with(|s| s.set(true));
}

/// A crashed (unsealed) single-extent archive: its files and the lengths after each append.
struct Pristine {
    name: i64,
    ts: Vec<u8>,
    idx: Vec<u8>,
    records: Vec<Record>,
    /// (ts_len, idx_len) after each append.
    lens: Vec<(u64, u64)>,
}

fn pristine(segments: usize, seg_len: usize) -> Pristine {
    let tmp = TempDir::new("pristine");
    let shared = load_shared(tmp.path(), "s");
    let mut w =
        ArchiveWriter::open(Arc::clone(&shared), WriterConfig::default(), T0).expect("open");
    let mut lens = Vec::new();
    let mut records = Vec::new();
    for i in 0..segments {
        let r = w
            .write(
                &segment(seg_len + i * 188, i as u64, 6000),
                T0 + i as i64 * 6000,
                T0,
            )
            .expect("write");
        records.push(r);
        let a = w.active_extent().expect("active");
        lens.push((a.data_len(), a.idx_len()));
    }
    let name = w.active_extent().expect("active").name_secs();
    drop(w); // crash
    let p = extent_paths(tmp.path(), name);
    Pristine {
        name,
        ts: fs::read(&p.ts).expect("ts"),
        idx: fs::read(&p.idx).expect("idx"),
        records,
        lens,
    }
}

/// Writes the (damaged) files of `p` into a fresh archive directory.
fn install(dir: &Path, p: &Pristine, ts: &[u8], idx: &[u8]) {
    let _ = fs::remove_dir_all(dir);
    let paths = extent_paths(dir, p.name);
    fs::create_dir_all(&paths.day_dir).expect("dir");
    fs::write(&paths.ts, ts).expect("ts");
    fs::write(&paths.idx, idx).expect("idx");
}

/// Recovers `dir` and checks it holds exactly the first `k` records of `p`, consistently, and
/// that the next recorder starts a new extent.
fn check_recovered(dir: &Path, p: &Pristine, k: usize, what: &str) {
    let report = recover_archive(dir).unwrap_or_else(|e| panic!("{what}: {e}"));
    let paths = extent_paths(dir, p.name);
    if k == 0 {
        assert!(report.extents.is_empty(), "{what}");
        assert!(!paths.ts.exists() && !paths.idx.exists(), "{what}");
        return;
    }
    assert_eq!(report.extents.len(), 1, "{what}");
    let info = report.extents[0];
    assert!(info.sealed(), "{what}");
    assert_eq!(info.records as usize, k, "{what}");
    let data_len = p.records[k - 1].data_end();
    assert_eq!(info.data_len, data_len, "{what}");
    assert_eq!(info.last_seq, p.records[k - 1].sequence, "{what}");
    assert_eq!(info.end_ms, p.records[k - 1].end_unix_ms(), "{what}");

    // Files: data cut to the last good record, index = header + k records + seal.
    let ts = fs::read(&paths.ts).expect("ts");
    assert_eq!(ts, p.ts[..data_len as usize], "{what}");
    let idx = fs::read(&paths.idx).expect("idx");
    assert_eq!(idx.len(), HEADER_LEN + (k + 1) * RECORD_LEN, "{what}");
    assert_eq!(
        read_index(&paths.idx).expect("index"),
        p.records[..k],
        "{what}"
    );
    let seal = Record::decode(&idx[idx.len() - RECORD_LEN..]).expect("seal");
    assert!(
        seal.is_seal() && seal.offset == data_len && seal.len as usize == k,
        "{what}"
    );
    let hex: String = Sha256::digest(&ts)
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect();
    let sum = fs::read_to_string(&paths.sum).expect("sum");
    assert!(sum.starts_with(&hex), "{what}");

    // Recovering again changes nothing; the next recorder opens a new extent.
    let again = recover_archive(dir).expect("again");
    assert_eq!(again.extents, report.extents, "{what}");
    let shared = load_shared(dir, "s");
    let mut w = ArchiveWriter::open(Arc::clone(&shared), WriterConfig::default(), T0 + 100_000)
        .expect("open");
    let r = w
        .write(&segment(376, 99, 6000), T0 + 100_000, T0 + 100_000)
        .expect("write");
    assert!(r.sequence > p.records[k - 1].sequence, "{what}");
    let ext: Vec<ExtentInfo> = read(&shared.index).all().copied().collect();
    assert_eq!(ext.len(), 2, "{what}");
    assert_ne!(ext[1].name_secs, p.name, "{what}");
}

#[test]
fn every_data_cut_point_of_the_last_two_appends() {
    no_sync();
    let p = pristine(4, 376);
    let tmp = TempDir::new("cut-ts");
    let dir = tmp.path().join("a");
    let from = p.lens[1].0;
    let to = p.lens[3].0;
    for cut in from..=to {
        install(&dir, &p, &p.ts[..cut as usize], &p.idx);
        let k = p.records.iter().take_while(|r| r.data_end() <= cut).count();
        check_recovered(&dir, &p, k, &format!("ts cut at {cut}"));
    }
}

#[test]
fn every_index_cut_point_of_the_last_two_appends() {
    no_sync();
    let p = pristine(4, 376);
    let tmp = TempDir::new("cut-idx");
    let dir = tmp.path().join("a");
    for cut in p.lens[1].1..=p.lens[3].1 {
        install(&dir, &p, &p.ts, &p.idx[..cut as usize]);
        let k = (cut as usize - HEADER_LEN) / RECORD_LEN;
        check_recovered(&dir, &p, k, &format!("idx cut at {cut}"));
    }
    // Index cut inside the header: the data cannot be located, the extent goes.
    for cut in [0usize, 1, 16, 31] {
        install(&dir, &p, &p.ts, &p.idx[..cut]);
        check_recovered(&dir, &p, 0, &format!("idx cut at {cut}"));
    }
}

#[test]
fn both_files_cut_together() {
    no_sync();
    let p = pristine(4, 376);
    let tmp = TempDir::new("cut-both");
    let dir = tmp.path().join("a");
    for ts_cut in (p.lens[1].0..=p.lens[3].0).step_by(61) {
        for idx_cut in p.lens[1].1..=p.lens[3].1 {
            install(
                &dir,
                &p,
                &p.ts[..ts_cut as usize],
                &p.idx[..idx_cut as usize],
            );
            let by_idx = (idx_cut as usize - HEADER_LEN) / RECORD_LEN;
            let by_ts = p
                .records
                .iter()
                .take_while(|r| r.data_end() <= ts_cut)
                .count();
            check_recovered(
                &dir,
                &p,
                by_idx.min(by_ts),
                &format!("cut ts {ts_cut} idx {idx_cut}"),
            );
        }
    }
}

#[test]
fn bit_flips_in_the_last_records() {
    no_sync();
    let p = pristine(4, 376);
    let tmp = TempDir::new("flip");
    let dir = tmp.path().join("a");
    let n = p.idx.len();
    for (rec_from_end, k) in [(1usize, 3usize), (2, 2)] {
        let start = n - rec_from_end * RECORD_LEN;
        for bit in 0..RECORD_LEN * 8 {
            let mut idx = p.idx.clone();
            idx[start + bit / 8] ^= 1 << (bit % 8);
            install(&dir, &p, &p.ts, &idx);
            check_recovered(
                &dir,
                &p,
                k,
                &format!("flip record -{rec_from_end} bit {bit}"),
            );
        }
    }
}

#[test]
fn zero_filled_tails_are_dropped() {
    no_sync();
    let p = pristine(3, 376);
    let tmp = TempDir::new("zeros");
    let dir = tmp.path().join("a");
    let mut ts = p.ts.clone();
    ts.extend_from_slice(&[0u8; 5000]);
    let mut idx = p.idx.clone();
    idx.extend_from_slice(&[0u8; 200]);
    install(&dir, &p, &ts, &idx);
    check_recovered(&dir, &p, 3, "zero tails");
}

#[test]
fn older_unsealed_extents_are_sealed_and_sealed_ones_trusted() {
    no_sync();
    let tmp = TempDir::new("older");
    let dir = tmp.path();
    let mut scratch = Vec::new();
    for (name, seq0) in [(1_796_000_000i64, 0u64), (1_796_000_600, 10)] {
        let mut w = ExtentWriter::create(dir, name, Header::new(1, name * 1000)).expect("create");
        for i in 0..3u64 {
            let input = RecordInput {
                sequence: seq0 + i,
                start_unix_ms: name * 1000 + i as i64 * 6000,
                start_pts: None,
                duration_90k: 540_000,
                flags: flags::KEYFRAME,
            };
            w.append_segment(&segment(500, i, 6000).parts, input, &mut scratch)
                .expect("append");
        }
        drop(w); // never sealed
    }
    let report = recover_archive(dir).expect("recover");
    assert_eq!(report.extents.len(), 2);
    assert_eq!(report.sealed, 2);
    assert!(report.extents.iter().all(ExtentInfo::sealed));

    // Second start: both are sealed now; the older one is only checked, not rewritten.
    let report2 = recover_archive(dir).expect("recover");
    assert_eq!(report2.extents, report.extents);
    assert_eq!(report2.sealed, 0);

    // An older sealed extent whose data file was cut externally is repaired.
    let p = extent_paths(dir, 1_796_000_000);
    let f = fs::OpenOptions::new()
        .write(true)
        .open(&p.ts)
        .expect("open");
    f.set_len(700).expect("truncate");
    let report3 = recover_archive(dir).expect("recover");
    assert_eq!(report3.extents[0].records, 1);
    assert_eq!(report3.extents[0].data_len, 500);
    assert_eq!(report3.extents[1], report.extents[1]);

    // A missing checksum sidecar is recreated.
    fs::remove_file(&p.sum).expect("rm sum");
    recover_archive(dir).expect("recover");
    assert!(p.sum.exists());
}

#[test]
fn unsupported_versions_are_skipped_and_kept() {
    no_sync();
    let tmp = TempDir::new("version");
    let dir = tmp.path();
    let paths = extent_paths(dir, 1_796_000_000);
    fs::create_dir_all(&paths.day_dir).expect("dir");
    let mut h = Header::new(1, 1);
    h.version = FORMAT_VERSION + 1;
    fs::write(&paths.idx, h.encode()).expect("idx");
    fs::write(&paths.ts, b"future").expect("ts");
    let report = recover_archive(dir).expect("recover");
    assert!(report.extents.is_empty());
    assert_eq!(report.skipped, 1);
    assert!(paths.ts.exists() && paths.idx.exists());
}

#[test]
fn stray_files_are_cleaned_up() {
    no_sync();
    let tmp = TempDir::new("stray");
    let dir = tmp.path();
    let paths = extent_paths(dir, 1_796_000_000);
    fs::create_dir_all(&paths.day_dir).expect("dir");
    fs::write(&paths.sum, b"orphan").expect("sum");
    fs::write(paths.day_dir.join("120000.sum.tmp"), b"x").expect("tmp");
    fs::write(paths.day_dir.join("notes.txt"), b"x").expect("other");
    fs::create_dir_all(dir.join("2026-01-01")).expect("empty day");
    let report = recover_archive(dir).expect("recover");
    assert!(report.extents.is_empty());
    assert!(!paths.sum.exists());
    assert!(!paths.day_dir.join("120000.sum.tmp").exists());
    assert!(paths.day_dir.join("notes.txt").exists());
    assert!(!dir.join("2026-01-01").exists());
}

// ---- property test ---------------------------------------------------------------------------

#[derive(Debug, Clone)]
enum Op {
    Append(usize),
    Sync,
    Roll,
    /// Crash: the unsynced tails of both files of the active extent are cut to a random length
    /// (fractions of 255), optionally with zero-filled junk behind; then recovery and a new
    /// writer.
    Crash(u8, u8, bool),
}

fn op() -> impl Strategy<Value = Op> {
    prop_oneof![
        6 => (1usize..3000).prop_map(Op::Append),
        2 => Just(Op::Sync),
        1 => Just(Op::Roll),
        2 => (any::<u8>(), any::<u8>(), any::<bool>()).prop_map(|(a, b, z)| Op::Crash(a, b, z)),
    ]
}

struct Model {
    /// (sequence, data) of every segment that must survive a crash.
    acked: Vec<(u64, Vec<u8>)>,
    /// Written since the last sync.
    pending: Vec<(u64, Vec<u8>)>,
}

fn cut_point(synced: u64, cur: u64, frac: u8) -> u64 {
    synced + (cur - synced) * u64::from(frac) / 255
}

fn verify(
    shared: &Arc<ArchiveShared>,
    model: &Model,
) -> Result<Vec<(u64, Vec<u8>)>, TestCaseError> {
    let dir = shared.dir();
    let reader = ArchiveReader::new(Arc::clone(shared), 2000);
    // No record outside its data file, every extent sealed and consistent.
    for e in reader.extents() {
        let p = extent_paths(&dir, e.name_secs);
        let ts_len = fs::metadata(&p.ts).map(|m| m.len()).unwrap_or(0);
        let recs = read_index(&p.idx).map_err(|e| TestCaseError::fail(e.to_string()))?;
        prop_assert!(e.sealed());
        prop_assert_eq!(e.data_len, ts_len);
        prop_assert_eq!(recs.len(), e.records as usize);
        for r in &recs {
            prop_assert!(r.data_end() <= ts_len, "record outside its data file");
        }
    }
    let metas = reader
        .segments(i64::MIN / 2, i64::MAX / 2)
        .map_err(|e| TestCaseError::fail(e.to_string()))?;
    let mut recovered = Vec::new();
    for m in &metas {
        let data = reader
            .read(m)
            .map_err(|e| TestCaseError::fail(e.to_string()))?
            .ok_or_else(|| TestCaseError::fail("segment vanished"))?;
        recovered.push((m.sequence, data.to_vec()));
    }
    // Sequences strictly increase (never reused).
    for w in recovered.windows(2) {
        prop_assert!(w[0].0 < w[1].0, "sequence reused or out of order");
    }
    // Every acknowledged segment is there, intact.
    for (seq, data) in &model.acked {
        let found = recovered.iter().find(|(s, _)| s == seq);
        prop_assert!(found.is_some(), "acknowledged segment {} lost", seq);
        prop_assert!(
            found.is_some_and(|(_, d)| d == data),
            "segment {} corrupted",
            seq
        );
    }
    // Whatever survived is a segment that was written, with its length. The content of an
    // unsynced survivor is only guaranteed on file systems that persist writes in order: one
    // that shows zeros for unsynced blocks after a crash (the `zeros` case) can keep the
    // record of an unsynced segment while its data are lost (AD-17 syncs every 2 s and has no
    // per-segment data checksum).
    for (seq, data) in &recovered {
        let written = model
            .acked
            .iter()
            .chain(model.pending.iter())
            .find(|(s, _)| s == seq);
        prop_assert!(
            written.is_some_and(|(_, d)| d.len() == data.len()),
            "unknown segment {}",
            seq
        );
    }
    Ok(recovered)
}

proptest! {
    #![proptest_config(ProptestConfig { cases: 256, ..ProptestConfig::default() })]

    #[test]
    fn crashes_never_lose_acknowledged_segments(ops in proptest::collection::vec(op(), 1..40)) {
        no_sync();
        let tmp = TempDir::new("prop");
        let dir = tmp.path().join("a");
        let cfg = WriterConfig {
            roll: crate::extent::RollPolicy { max_duration_ms: 60_000, max_bytes: 8000 },
            ..WriterConfig::default()
        };
        let mut shared = load_shared(&dir, "a");
        let mut now = T0;
        let mut w = ArchiveWriter::open(Arc::clone(&shared), cfg, now).expect("open");
        let mut model = Model { acked: Vec::new(), pending: Vec::new() };
        let mut seed = 0u64;
        for op in ops {
            match op {
                Op::Append(len) => {
                    seed += 1;
                    now += 1000;
                    let seg = segment(len, seed, 1000);
                    let active_before = w.active_extent().map(ExtentWriter::name_secs);
                    let r = w.write(&seg, now, now - 5000).expect("write");
                    // A roll seals (and syncs) the previous extent.
                    if active_before.is_some() && active_before != w.active_extent().map(ExtentWriter::name_secs) {
                        model.acked.append(&mut model.pending);
                    }
                    let mut data = Vec::new();
                    for p in &seg.parts { data.extend_from_slice(p); }
                    model.pending.push((r.sequence, data));
                }
                Op::Sync => {
                    w.sync().expect("sync");
                    model.acked.append(&mut model.pending);
                }
                Op::Roll => {
                    w.close_extent().expect("roll");
                    model.acked.append(&mut model.pending);
                }
                Op::Crash(a, b, zeros) => {
                    if let Some(active) = w.active_extent() {
                        let (ts_s, idx_s) = active.synced_lens();
                        let (ts_c, idx_c) = (active.data_len(), active.idx_len());
                        let paths = active.paths().clone();
                        drop(w);
                        let cut = |p: &Path, len: u64| {
                            let f = fs::OpenOptions::new().write(true).open(p).expect("open");
                            f.set_len(len).expect("set_len");
                            if zeros { f.set_len(len + 100).expect("extend"); }
                        };
                        // Before the first sync even the header may be lost (nothing of the
                        // extent is acknowledged then).
                        cut(&paths.ts, cut_point(ts_s, ts_c, a));
                        cut(&paths.idx, cut_point(idx_s, idx_c, b));
                    } else {
                        drop(w);
                    }
                    shared = load_shared(&dir, "a");
                    let recovered = verify(&shared, &model)?;
                    // Recovery sealed what survived: all of it is durable now.
                    model.acked = recovered;
                    model.pending.clear();
                    now += 10_000;
                    w = ArchiveWriter::open(Arc::clone(&shared), cfg, now).expect("open");
                }
            }
        }
        // Final crash without any truncation of synced data.
        drop(w);
        let shared = load_shared(&dir, "a");
        verify(&shared, &model)?;
    }
}
