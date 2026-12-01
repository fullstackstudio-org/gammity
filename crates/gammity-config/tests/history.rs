//! Config versions (AD-42) through the store: what is saved, when, and by whom.

#![allow(clippy::unwrap_used, clippy::expect_used)]

use std::path::PathBuf;

use gammity_config::{
    Config, ConfigStore, MutationError, MutationMeta, ReloadOutcome, Revision, VersionSource,
};

struct TempDir(PathBuf);

impl TempDir {
    fn new(name: &str) -> Self {
        let dir = std::env::temp_dir().join(format!(
            "gammity-hist-{name}-{}-{:?}",
            std::process::id(),
            std::thread::current().id()
        ));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).expect("temp dir");
        Self(dir)
    }

    fn file(&self) -> PathBuf {
        self.0.join("gammity.json")
    }
}

impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

const ONE: &str = r#"{ "version": 1, "streams": [
    { "id": "a", "inputs": [{ "type": "file", "id": "f", "path": "/a.ts" }] }
] }"#;
const TWO: &str = r#"{ "version": 1, "streams": [
    { "id": "a", "name": "A", "inputs": [{ "type": "file", "id": "f", "path": "/a.ts" }] },
    { "id": "b", "inputs": [{ "type": "file", "id": "f", "path": "/b.ts" }] }
] }"#;

fn rename(name: &'static str) -> impl FnOnce(&mut Config) -> Result<(), MutationError> {
    move |c| {
        c.streams[0].name = Some(name.to_owned());
        Ok(())
    }
}

#[test]
fn the_starting_config_is_the_first_version() {
    let dir = TempDir::new("start");
    std::fs::write(dir.file(), ONE).unwrap();
    let store = ConfigStore::open(dir.file()).unwrap();
    let list = store.history().list().unwrap();
    assert_eq!(list.len(), 1);
    assert_eq!(list[0].source, VersionSource::Start);
    assert_eq!(list[0].revision, store.revision().short());
    assert_eq!(store.history().read(&list[0]).unwrap(), ONE.as_bytes());

    // A restart of the same file adds nothing; a changed file adds a version.
    drop(store);
    let again = ConfigStore::open(dir.file()).unwrap();
    assert_eq!(again.history().list().unwrap().len(), 1);
    std::fs::write(dir.file(), TWO).unwrap();
    let changed = ConfigStore::open(dir.file()).unwrap();
    assert_eq!(changed.history().list().unwrap().len(), 2);
}

#[test]
fn every_accepted_change_saves_a_version() {
    let dir = TempDir::new("changes");
    std::fs::write(dir.file(), ONE).unwrap();
    let store = ConfigStore::open(dir.file()).unwrap();

    // An API mutation, by somebody.
    let meta = MutationMeta {
        actor: Some("ann".to_owned()),
        source: VersionSource::Api,
        shared: gammity_config::store::SharedTag::default(),
    };
    let applied = store
        .apply_mutation_as(&meta, store.revision().short(), rename("Renamed"))
        .unwrap();
    let written = std::fs::read(dir.file()).unwrap();
    // A reload of an edited file.
    std::fs::write(dir.file(), TWO).unwrap();
    let ReloadOutcome::Changed { revision, .. } = store.reload_as(Some("bob")) else {
        panic!("expected a change");
    };

    let list = store.history().list().unwrap();
    assert_eq!(list.len(), 3, "{list:?}");
    assert_eq!(list[0].source, VersionSource::File);
    assert_eq!(list[0].actor.as_deref(), Some("bob"));
    assert_eq!(list[0].revision, revision.short());
    assert_eq!(list[0].summary.expect("summary").streams, 2);
    assert_eq!(list[1].source, VersionSource::Api);
    assert_eq!(list[1].actor.as_deref(), Some("ann"));
    assert_eq!(list[1].revision, applied.revision.short());
    // The version holds exactly the bytes the mutation wrote.
    assert_eq!(store.history().read(&list[1]).unwrap(), written);
    assert_eq!(list[2].source, VersionSource::Start);

    // A file edit with no actor named is attributed to the file.
    std::fs::write(dir.file(), ONE).unwrap();
    store.reload();
    assert_eq!(
        store.history().list().unwrap()[0].actor.as_deref(),
        Some("file")
    );
}

#[test]
fn what_is_not_a_change_saves_nothing() {
    let dir = TempDir::new("nochange");
    std::fs::write(dir.file(), ONE).unwrap();
    let store = ConfigStore::open(dir.file()).unwrap();
    // The same file again, a refused mutation, an invalid file and a conflict.
    assert!(matches!(store.reload(), ReloadOutcome::Unchanged));
    let rev = store.revision();
    assert!(
        store
            .apply_mutation(rev.short(), |c| {
                c.streams[0].id = "Invalid Id".to_owned();
                Ok(())
            })
            .is_err()
    );
    assert!(
        store
            .apply_mutation("0000000000000000", rename("x"))
            .is_err()
    );
    std::fs::write(dir.file(), "{ nope").unwrap();
    assert!(matches!(store.reload(), ReloadOutcome::Invalid(_)));
    assert_eq!(store.history().list().unwrap().len(), 1);
}

#[test]
fn the_own_write_is_one_version_not_two() {
    let dir = TempDir::new("ownwrite");
    std::fs::write(dir.file(), ONE).unwrap();
    let store = ConfigStore::open(dir.file()).unwrap();
    store
        .apply_mutation(store.revision().short(), rename("Renamed"))
        .unwrap();
    // The watcher sees the file the store just wrote.
    assert!(matches!(store.reload(), ReloadOutcome::OwnWrite));
    assert_eq!(store.history().list().unwrap().len(), 2);
}

#[test]
fn keep_limits_the_versions_and_zero_switches_them_off() {
    let dir = TempDir::new("keep");
    std::fs::write(
        dir.file(),
        r#"{ "version": 1, "settings": { "config_history": { "keep": 3 } }, "streams": [
            { "id": "a", "inputs": [{ "type": "file", "id": "f", "path": "/a.ts" }] } ] }"#,
    )
    .unwrap();
    let store = ConfigStore::open(dir.file()).unwrap();
    for name in ["one", "two", "three", "four"] {
        store
            .apply_mutation(store.revision().short(), rename(name))
            .unwrap();
    }
    assert_eq!(store.history().list().unwrap().len(), 3);

    // Switching it off applies at once: the change that does it is not saved either.
    store
        .apply_mutation(store.revision().short(), |c| {
            c.settings.config_history.keep = 0;
            Ok(())
        })
        .unwrap();
    store
        .apply_mutation(store.revision().short(), rename("five"))
        .unwrap();
    assert_eq!(store.history().list().unwrap().len(), 3);
}

#[test]
fn a_failing_history_never_fails_the_change() {
    let dir = TempDir::new("failing");
    std::fs::write(dir.file(), ONE).unwrap();
    let store = ConfigStore::open(dir.file()).unwrap();
    // A file where the directory should be.
    std::fs::remove_dir_all(store.history().dir()).unwrap();
    std::fs::write(store.history().dir(), "in the way").unwrap();
    let rev = store
        .apply_mutation(store.revision().short(), rename("Renamed"))
        .expect("the change still succeeds");
    assert_eq!(store.revision(), rev);
    assert_eq!(
        Revision::of(&std::fs::read(dir.file()).unwrap()),
        rev,
        "and the file was written"
    );
}
