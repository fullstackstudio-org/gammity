//! Tests of [`SubscriberStore`]: mutations, reads, recovery after a crash at any point of a
//! write, compaction, and a property test against a plain map.

use std::{
    collections::BTreeMap,
    fs,
    path::{Path, PathBuf},
    sync::atomic::{AtomicU64, Ordering},
};

use proptest::prelude::*;

use super::{
    log::{self, LOG_FILE, SNAPSHOT_FILE, SNAPSHOT_TMP_FILE, SnapshotFile},
    tests::temp_dir,
    *,
};

static CLOCK: AtomicU64 = AtomicU64::new(1_000);

fn clock() -> u64 {
    CLOCK.load(Ordering::Relaxed)
}

fn options() -> StoreOptions {
    StoreOptions {
        clock,
        ..StoreOptions::default()
    }
}

fn open(dir: &Path) -> SubscriberStore {
    SubscriberStore::open_with(dir, options()).unwrap()
}

fn rt() -> tokio::runtime::Runtime {
    tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap()
}

fn all(store: &SubscriberStore) -> BTreeMap<u64, Subscriber> {
    store
        .list(&ListQuery::default(), 0)
        .items
        .into_iter()
        .map(|s| (s.id, (*s).clone()))
        .collect()
}

fn new(name: &str) -> NewSubscriber {
    NewSubscriber::new(name, format!("pw-{name}"))
}

/// Copies the files of a store as they are on disk now: since every acknowledged mutation
/// is synced, that is exactly what a crash at this moment leaves behind.
fn crash_image(from: &Path, tag: &str) -> PathBuf {
    let to = temp_dir(tag);
    for name in [SNAPSHOT_FILE, LOG_FILE, SNAPSHOT_TMP_FILE] {
        if from.join(name).exists() {
            fs::copy(from.join(name), to.join(name)).unwrap();
        }
    }
    to
}

#[test]
fn committed_changes_are_broadcast_with_before_and_after() {
    let dir = temp_dir("changes");
    let rt = rt();
    rt.block_on(async {
        let store = open(&dir);
        let mut changes = store.changes();
        let ann = store.create(new("ann")).await.unwrap();
        let patch = SubscriberPatch {
            enabled: Some(false),
            ..SubscriberPatch::default()
        };
        store.update(ann.id, patch).await.unwrap();
        // A refused mutation reports nothing.
        assert!(store.create(new("ann")).await.is_err());
        store.delete(ann.id).await.unwrap();

        let created = changes.recv().await.unwrap();
        assert_eq!(created.id, ann.id);
        assert!(created.before.is_none());
        assert!(created.after.as_ref().unwrap().enabled);
        let updated = changes.recv().await.unwrap();
        assert!(updated.before.as_ref().unwrap().enabled);
        assert!(!updated.after.as_ref().unwrap().enabled);
        let deleted = changes.recv().await.unwrap();
        assert!(deleted.before.is_some());
        assert!(deleted.after.is_none());
        assert!(changes.try_recv().is_err());
    });
}

#[test]
fn mutations_persist_across_reopen() {
    let dir = temp_dir("persist");
    let rt = rt();
    let store = open(&dir);
    let a = rt.block_on(store.create(new("alice"))).unwrap();
    let b = rt.block_on(store.create(new("bob"))).unwrap();
    assert_eq!((a.id, b.id), (1, 2));
    assert_eq!(a.created_at, 1_000);
    let patched = rt
        .block_on(store.update(
            a.id,
            SubscriberPatch {
                username: Some("alice2".into()),
                packages: Some(vec!["gold".into()]),
                ..SubscriberPatch::default()
            },
        ))
        .unwrap();
    assert_eq!(patched.username, "alice2");
    assert!(store.by_username("alice").is_none());
    assert_eq!(store.by_username("alice2").unwrap().id, 1);
    let gone = rt.block_on(store.delete(b.id)).unwrap();
    assert_eq!(gone.username, "bob");
    let before = all(&store);

    // Reopen from the log alone (no compaction), then after a clean close (snapshot).
    let reopened = open(&crash_image(&dir, "persist-crash"));
    assert_eq!(all(&reopened), before);
    rt.block_on(store.close()).unwrap();
    assert_eq!(fs::metadata(dir.join(LOG_FILE)).unwrap().len(), 0);
    let store = open(&dir);
    assert_eq!(all(&store), before);
    // Ids are never reused, not even the deleted highest one.
    let c = rt.block_on(store.create(new("carol"))).unwrap();
    assert_eq!(c.id, 3);
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt as _;
        let mode = |p: &Path| fs::metadata(p).unwrap().permissions().mode() & 0o777;
        assert_eq!(mode(&dir.join(SNAPSHOT_FILE)), 0o600);
        assert_eq!(mode(&dir.join(LOG_FILE)), 0o600);
        let fresh = temp_dir("modes").join("subscribers");
        drop(open(&fresh));
        assert_eq!(mode(&fresh), 0o700);
    }
}

#[test]
fn refused_mutations_change_nothing() {
    let dir = temp_dir("refused");
    let rt = rt();
    let store = open(&dir);
    rt.block_on(store.create(new("alice"))).unwrap();
    let log_len = fs::metadata(dir.join(LOG_FILE)).unwrap().len();
    assert_eq!(
        rt.block_on(store.create(new("alice"))),
        Err(StoreError::UsernameTaken("alice".into()))
    );
    assert!(matches!(
        rt.block_on(store.create(NewSubscriber::new("bad name", ""))),
        Err(StoreError::Invalid(issues)) if issues.len() == 2
    ));
    assert_eq!(
        rt.block_on(store.update(9, SubscriberPatch::default())),
        Err(StoreError::NotFound(9))
    );
    assert_eq!(rt.block_on(store.delete(9)), Err(StoreError::NotFound(9)));
    assert_eq!(fs::metadata(dir.join(LOG_FILE)).unwrap().len(), log_len);
    assert_eq!(store.len(), 1);
    // A refused create does not use up an id.
    assert_eq!(rt.block_on(store.create(new("bob"))).unwrap().id, 2);
}

#[test]
fn bulk_is_all_or_nothing() {
    let dir = temp_dir("bulk");
    let rt = rt();
    let store = open(&dir);
    rt.block_on(store.create(new("a"))).unwrap();
    // A rename frees a name for a create in the same batch; a delete frees one too.
    let out = rt
        .block_on(store.bulk(vec![
            Op::Update(
                1,
                SubscriberPatch {
                    username: Some("x".into()),
                    ..SubscriberPatch::default()
                },
            ),
            Op::Create(new("a")),
            Op::Create(new("b")),
            Op::Delete(3),
            Op::Create(new("b")),
        ]))
        .unwrap();
    assert_eq!(out.len(), 5);
    assert_eq!(
        out.iter().map(|s| s.id).collect::<Vec<_>>(),
        [1, 2, 3, 3, 4]
    );
    let names: Vec<String> = all(&store).into_values().map(|s| s.username).collect();
    assert_eq!(names, ["x", "a", "b"]);
    let before = all(&store);
    let err = rt
        .block_on(store.bulk(vec![Op::Create(new("c")), Op::Create(new("c"))]))
        .unwrap_err();
    assert_eq!(
        err,
        StoreError::Batch {
            index: 1,
            error: Box::new(StoreError::UsernameTaken("c".into()))
        }
    );
    assert_eq!(all(&store), before);
    assert_eq!(all(&open(&crash_image(&dir, "bulk-crash"))), before);
}

#[test]
fn list_search_filters_counts_and_paging() {
    let dir = temp_dir("list");
    let rt = rt();
    let store = open(&dir);
    let mut ops = Vec::new();
    for i in 0..20u64 {
        let mut s = new(&format!("user{i:02}"));
        s.packages = if i % 2 == 0 {
            vec!["gold".into()]
        } else {
            vec!["silver".into()]
        };
        s.enabled = i != 3;
        s.trial = i == 4;
        s.expires_at = (i == 5).then_some(500);
        if i == 6 {
            s.notes = "Paid by BANK".into();
        }
        ops.push(Op::Create(s));
    }
    rt.block_on(store.bulk(ops)).unwrap();
    let now = 1_000;
    assert_eq!(
        store.counts(now),
        StateCounts {
            total: 20,
            active: 17,
            expired: 1,
            disabled: 1,
            trial: 1
        }
    );
    let q = |query: ListQuery| -> (usize, Vec<String>) {
        let page = store.list(&query, now);
        (
            page.total,
            page.items.iter().map(|s| s.username.clone()).collect(),
        )
    };
    assert_eq!(
        q(ListQuery {
            search: Some("bank".into()),
            ..ListQuery::default()
        }),
        (1, vec!["user06".into()])
    );
    assert_eq!(
        q(ListQuery {
            search: Some("USER1".into()),
            limit: 3,
            offset: 2,
            ..ListQuery::default()
        }),
        (10, vec!["user12".into(), "user13".into(), "user14".into()])
    );
    assert_eq!(
        q(ListQuery {
            state: Some(SubscriberState::Expired),
            ..ListQuery::default()
        })
        .1,
        ["user05"]
    );
    assert_eq!(
        q(ListQuery {
            package: Some("silver".into()),
            sort: SortKey::Username,
            descending: true,
            limit: 2,
            ..ListQuery::default()
        }),
        (10, vec!["user19".into(), "user17".into()])
    );
    assert_eq!(
        q(ListQuery {
            sort: SortKey::ExpiresAt,
            limit: 1,
            ..ListQuery::default()
        })
        .1,
        ["user05"]
    );
    assert_eq!(
        store.package_counts(),
        BTreeMap::from([("gold".into(), 10), ("silver".into(), 10)])
    );
}

/// Truncating the log at every offset inside the last batch loads either the state before
/// the batch or (at the full length) the state after it; never anything in between.
#[test]
fn a_crash_at_any_offset_of_the_last_batch_loads_a_consistent_state() {
    let dir = temp_dir("torn");
    let rt = rt();
    let store = open(&dir);
    rt.block_on(store.create(new("a"))).unwrap();
    rt.block_on(store.create(new("b"))).unwrap();
    rt.block_on(store.compact()).unwrap();
    rt.block_on(store.update(
        1,
        SubscriberPatch {
            notes: Some("x".into()),
            ..SubscriberPatch::default()
        },
    ))
    .unwrap();
    let before = all(&store);
    let len_before = fs::metadata(dir.join(LOG_FILE)).unwrap().len();
    rt.block_on(store.bulk(vec![
        Op::Create(new("c")),
        Op::Delete(2),
        Op::Update(
            1,
            SubscriberPatch {
                enabled: Some(false),
                ..SubscriberPatch::default()
            },
        ),
    ]))
    .unwrap();
    let after = all(&store);
    let image = crash_image(&dir, "torn-image");
    let log_bytes = fs::read(image.join(LOG_FILE)).unwrap();
    let full = log_bytes.len() as u64;
    for cut in len_before..=full {
        let d = crash_image(&image, "torn-cut");
        fs::write(
            d.join(LOG_FILE),
            &log_bytes[..usize::try_from(cut).unwrap()],
        )
        .unwrap();
        let reopened = open(&d);
        let expected = if cut == full { &after } else { &before };
        assert_eq!(&all(&reopened), expected, "cut at {cut} of {full}");
        // The damaged tail is gone, so a new mutation lands after the last good batch.
        let created = rt.block_on(reopened.create(new("z"))).unwrap();
        rt.block_on(reopened.close()).unwrap();
        let again = open(&d);
        assert_eq!(
            again.get(created.id).as_deref(),
            Some(&created),
            "cut at {cut}"
        );
        assert_eq!(again.len(), expected.len() + 1);
        let _ = fs::remove_dir_all(&d);
    }
}

/// A compaction interrupted after the new snapshot is in place but before the log is
/// emptied (and one interrupted before the rename) both load the acknowledged state.
#[test]
fn an_interrupted_compaction_loads_a_consistent_state() {
    let dir = temp_dir("compact-crash");
    let rt = rt();
    let store = open(&dir);
    rt.block_on(store.create(new("a"))).unwrap();
    rt.block_on(store.compact()).unwrap();
    for name in ["b", "c", "d"] {
        rt.block_on(store.create(new(name))).unwrap();
    }
    rt.block_on(store.delete(1)).unwrap();
    store.touch(2, 1_234);
    let state = all(&store);
    let image = crash_image(&dir, "compact-image");

    // Generation 1: the old snapshot plus the full log.
    assert_eq!(all(&open(&crash_image(&image, "gen1"))), state);

    // Before the rename: a complete or half-written temporary snapshot is ignored.
    let d = crash_image(&image, "tmp");
    fs::write(d.join(SNAPSHOT_TMP_FILE), b"{\"version\":1,\"seq\":").unwrap();
    assert_eq!(all(&open(&d)), state);
    assert!(!d.join(SNAPSHOT_TMP_FILE).exists());

    // Generation 2: the new snapshot is in place, the log was not emptied yet.
    let d = crash_image(&image, "gen2");
    let loaded = log::load(&d).unwrap();
    let mut subscribers: Vec<Subscriber> = loaded
        .records
        .by_id
        .values()
        .map(|s| (**s).clone())
        .collect();
    subscribers.sort_unstable_by_key(|s| s.id);
    log::write_snapshot(
        &d,
        &SnapshotFile {
            version: log::FORMAT_VERSION,
            seq: loaded.seq,
            next_id: loaded.next_id,
            subscribers,
            last_seen: BTreeMap::from([(2, 1_234)]),
        },
    )
    .unwrap();
    let reopened = open(&d);
    assert_eq!(all(&reopened), state);
    assert_eq!(reopened.last_seen(2), Some(1_234));
    // Mutations go on with sequence numbers above the snapshot's.
    let e = rt.block_on(reopened.create(new("e"))).unwrap();
    assert_eq!(e.id, 5);
    rt.block_on(reopened.close()).unwrap();
    let again = open(&d);
    assert_eq!(again.len(), state.len() + 1);
}

#[test]
fn compaction_runs_after_the_line_limit_and_keeps_last_seen() {
    let dir = temp_dir("compact");
    let rt = rt();
    let store = SubscriberStore::open_with(
        &dir,
        StoreOptions {
            compact_lines: 4,
            ..options()
        },
    )
    .unwrap();
    for i in 0..3 {
        rt.block_on(store.create(new(&format!("u{i}")))).unwrap();
    }
    assert!(fs::metadata(dir.join(LOG_FILE)).unwrap().len() > 0);
    assert!(!dir.join(SNAPSHOT_FILE).exists());
    store.touch(1, 5_000);
    store.touch(1, 4_000);
    store.touch(99, 4_000);
    assert_eq!(store.last_seen(1), Some(5_000));
    assert_eq!(store.last_seen(99), None);
    // last_seen alone is not written to the log.
    assert_eq!(open(&crash_image(&dir, "no-seen")).last_seen(1), None);
    rt.block_on(store.create(new("u3"))).unwrap();
    // The fourth line triggered a compaction (the reply comes before it, so wait for it).
    rt.block_on(store.compact()).unwrap();
    assert_eq!(fs::metadata(dir.join(LOG_FILE)).unwrap().len(), 0);
    let reopened = open(&crash_image(&dir, "seen"));
    assert_eq!(reopened.len(), 4);
    assert_eq!(reopened.last_seen(1), Some(5_000));
    rt.block_on(store.delete(1)).unwrap();
    assert_eq!(store.last_seen(1), None);
}

#[test]
fn a_newer_snapshot_is_refused() {
    let dir = temp_dir("newer");
    fs::write(
        dir.join(SNAPSHOT_FILE),
        r#"{"version":2,"seq":0,"next_id":1,"subscribers":[]}"#,
    )
    .unwrap();
    let err = SubscriberStore::open(&dir).unwrap_err();
    assert!(matches!(
        err,
        OpenError::NewerVersion {
            file: SNAPSHOT_FILE,
            found: 2
        }
    ));
}

#[test]
fn close_stops_mutations_but_not_reads() {
    let dir = temp_dir("close");
    let rt = rt();
    let store = open(&dir);
    rt.block_on(store.create(new("a"))).unwrap();
    rt.block_on(store.close()).unwrap();
    assert_eq!(rt.block_on(store.create(new("b"))), Err(StoreError::Closed));
    assert!(store.by_username("a").is_some());
}

#[test]
fn the_store_never_writes_passwords_to_debug_output() {
    let dir = temp_dir("debug");
    let rt = rt();
    let store = open(&dir);
    let s = rt
        .block_on(store.create(NewSubscriber::new("a", "hunter2")))
        .unwrap();
    assert!(!format!("{store:?} {s:?}").contains("hunter2"));
}

// ---- property test: random mutation sequences against a plain map ----

#[derive(Debug, Clone)]
enum Action {
    Create(u8),
    Rename(u8, u8),
    Notes(u8),
    Delete(u8),
    Bulk(Vec<(u8, u8)>),
    Compact,
    Reopen,
}

fn action() -> impl Strategy<Value = Action> {
    prop_oneof![
        4 => any::<u8>().prop_map(|n| Action::Create(n % 12)),
        2 => (any::<u8>(), any::<u8>()).prop_map(|(i, n)| Action::Rename(i % 16, n % 12)),
        2 => any::<u8>().prop_map(|i| Action::Notes(i % 16)),
        2 => any::<u8>().prop_map(|i| Action::Delete(i % 16)),
        1 => proptest::collection::vec((any::<u8>(), any::<u8>()), 1..5)
            .prop_map(|v| Action::Bulk(v.into_iter().map(|(a, b)| (a % 3, b % 12)).collect())),
        1 => Just(Action::Compact),
        1 => Just(Action::Reopen),
    ]
}

/// The reference: id to (username, notes), plus the next id.
#[derive(Debug, Clone, Default, PartialEq)]
struct Model {
    rows: BTreeMap<u64, (String, String)>,
    next: u64,
}

impl Model {
    fn taken(&self, name: &str, id: u64) -> bool {
        self.rows.iter().any(|(k, (n, _))| n == name && *k != id)
    }

    /// Applies `op` to a copy; `None` when the store must refuse it.
    fn apply(&self, op: &Op) -> Option<Self> {
        let mut m = self.clone();
        match op {
            Op::Create(n) => {
                if m.taken(&n.username, u64::MAX) {
                    return None;
                }
                m.rows.insert(m.next, (n.username.clone(), n.notes.clone()));
                m.next += 1;
            }
            Op::Update(id, p) => {
                let row = m.rows.get(id)?.clone();
                let name = p.username.clone().unwrap_or(row.0);
                if m.taken(&name, *id) {
                    return None;
                }
                m.rows.insert(*id, (name, p.notes.clone().unwrap_or(row.1)));
            }
            Op::Delete(id) => {
                m.rows.remove(id)?;
            }
        }
        Some(m)
    }
}

fn to_op(kind: u8, arg: u8, salt: usize) -> Op {
    match kind {
        0 => Op::Create(new(&format!("n{arg}"))),
        1 => Op::Update(
            u64::from(arg % 16),
            SubscriberPatch {
                notes: Some(format!("note {salt}")),
                ..SubscriberPatch::default()
            },
        ),
        _ => Op::Delete(u64::from(arg % 16)),
    }
}

fn observed(store: &SubscriberStore) -> BTreeMap<u64, (String, String)> {
    all(store)
        .into_values()
        .map(|s| (s.id, (s.username, s.notes)))
        .collect()
}

proptest! {
    #![proptest_config(ProptestConfig::with_cases(48))]

    #[test]
    fn random_mutations_match_a_model(actions in proptest::collection::vec(action(), 1..40)) {
        let dir = temp_dir("prop");
        let rt = rt();
        let opts = StoreOptions { compact_lines: 7, ..options() };
        let mut store = SubscriberStore::open_with(&dir, opts).unwrap();
        let mut model = Model { next: 1, ..Model::default() };
        for (step, action) in actions.into_iter().enumerate() {
            let ops = match action {
                Action::Create(n) => vec![Op::Create(new(&format!("n{n}")))],
                Action::Rename(i, n) => vec![Op::Update(u64::from(i), SubscriberPatch {
                    username: Some(format!("n{n}")),
                    ..SubscriberPatch::default()
                })],
                Action::Notes(i) => vec![to_op(1, i, step)],
                Action::Delete(i) => vec![Op::Delete(u64::from(i))],
                Action::Bulk(v) => v.into_iter().map(|(k, a)| to_op(k, a, step)).collect(),
                Action::Compact => {
                    rt.block_on(store.compact()).unwrap();
                    continue;
                }
                Action::Reopen => {
                    // A crash: no close, the files as they are.
                    let image = crash_image(store.dir(), "prop-reopen");
                    drop(store);
                    store = SubscriberStore::open_with(&image, opts).unwrap();
                    prop_assert_eq!(observed(&store), model.rows.clone());
                    continue;
                }
            };
            let expected = ops.iter().try_fold(model.clone(), |m, op| m.apply(op));
            let result = rt.block_on(store.bulk(ops));
            match expected {
                Some(m) => {
                    prop_assert!(result.is_ok(), "{:?}", result);
                    model = m;
                }
                None => prop_assert!(result.is_err()),
            }
            prop_assert_eq!(observed(&store), model.rows.clone());
        }
        let dir = store.dir().to_path_buf();
        let image = crash_image(&dir, "prop-final");
        prop_assert_eq!(&observed(&SubscriberStore::open_with(&image, opts).unwrap()), &model.rows);
        rt.block_on(store.close()).unwrap();
        prop_assert_eq!(observed(&SubscriberStore::open_with(&dir, opts).unwrap()), model.rows);
    }
}

// ---- performance (AD-30 targets; run on the VM, see docs/perf.md) ----

/// 100,000 subscribers load in under 2 s and a lookup by username takes under 1 µs.
/// `cargo test -p gammity-api --release -- --ignored subscriber_store_perf --nocapture`
#[test]
#[ignore = "performance measurement; run explicitly in release mode"]
fn subscriber_store_perf() {
    use std::time::Instant;
    const N: u64 = 100_000;
    let dir = temp_dir("perf");
    let rt = rt();
    let store = open(&dir);
    let started = Instant::now();
    for chunk in 0..N / 10_000 {
        let ops = (0..10_000)
            .map(|i| {
                let n = chunk * 10_000 + i;
                let mut s = new(&format!("subscriber{n:06}"));
                s.packages = vec!["gold".into(), "sport".into()];
                s.expires_at = Some(2_000_000_000);
                s.allowed_ips = vec!["192.0.2.0/24".parse().unwrap()];
                Op::Create(s)
            })
            .collect();
        rt.block_on(store.bulk(ops)).unwrap();
    }
    let created = started.elapsed();
    // Every bulk above passed the line limit, so a compaction follows it; measure one on
    // its own and the single mutations after it.
    let started = Instant::now();
    rt.block_on(store.compact()).unwrap();
    let compaction = started.elapsed();
    let mut mutations = Vec::new();
    for i in 0..20u64 {
        let single = Instant::now();
        rt.block_on(store.update(
            5 + i,
            SubscriberPatch {
                notes: Some("renewed".into()),
                ..SubscriberPatch::default()
            },
        ))
        .unwrap();
        mutations.push(single.elapsed());
    }
    mutations.sort_unstable();
    let mutation = mutations[mutations.len() / 2];
    rt.block_on(store.close()).unwrap();
    let snapshot_bytes = fs::metadata(dir.join(SNAPSHOT_FILE)).unwrap().len();
    drop(store);

    let started = Instant::now();
    let store = open(&dir);
    let load = started.elapsed();
    assert_eq!(store.len(), usize::try_from(N).unwrap());

    let names: Vec<String> = (0..1000)
        .map(|n| format!("subscriber{:06}", n * 97))
        .collect();
    let rounds = 1000;
    let started = Instant::now();
    let mut hits = 0usize;
    for _ in 0..rounds {
        for name in &names {
            hits += usize::from(store.by_username(name).is_some());
        }
    }
    let per_lookup = started.elapsed() / u32::try_from(rounds * names.len()).unwrap();
    assert_eq!(hits, rounds * names.len());
    let started = Instant::now();
    let mut found = 0usize;
    for _ in 0..10 {
        for id in 1..=10_000u64 {
            found += usize::from(store.get(id).is_some());
        }
    }
    let per_get = started.elapsed() / 100_000;
    assert_eq!(found, 100_000);
    println!(
        "subscriber store: {N} created in {created:?} (bulk of 10,000), compaction \
         {compaction:?}, one update (median of 20) {mutation:?}, snapshot {snapshot_bytes} \
         bytes, load {load:?}, lookup by username {per_lookup:?}, by id {per_get:?}"
    );
    assert!(load.as_secs_f64() < 2.0, "load took {load:?}");
    assert!(per_lookup.as_nanos() < 1000, "lookup took {per_lookup:?}");
}
