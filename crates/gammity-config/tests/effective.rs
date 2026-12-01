//! The effective config through the store (task 15L.5).
//!
//! - Without an overlay the effective config is the file config itself (the same `Arc`) for
//!   every example and fixture config of the repo, after reloads and mutations, and the diff
//!   between them is empty: a server without a `link` or `cluster` section applies exactly
//!   what it applied before.
//! - With an overlay, nothing derived ever reaches the config file or the saved versions,
//!   whatever sequence of mutations, reloads and overlay changes runs.

#![allow(clippy::unwrap_used, clippy::expect_used)]

use std::path::{Path, PathBuf};
use std::sync::Arc;

use gammity_config::model::Stream;
use gammity_config::{
    Config, ConfigStore, DerivedPart, DerivedStream, Origin, Overlay, Part, ReloadOutcome,
};
use proptest::prelude::*;

struct TempDir(PathBuf);

impl TempDir {
    fn new(name: &str) -> Self {
        let dir = std::env::temp_dir().join(format!(
            "gammity-effective-{name}-{}-{:?}",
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

/// Every config of the repo: the examples and the gammity configs the importer's fixtures
/// expect.
fn repo_configs() -> Vec<(String, String)> {
    let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("../..");
    let mut out = Vec::new();
    for dir in ["examples", "crates/gammity-import/tests/fixtures"] {
        let mut entries: Vec<PathBuf> = std::fs::read_dir(root.join(dir))
            .unwrap()
            .map(|e| e.unwrap().path())
            .collect();
        entries.sort();
        for path in entries {
            let name = path.file_name().unwrap().to_string_lossy().into_owned();
            let usable = if dir == "examples" {
                name.ends_with(".json")
            } else {
                name.ends_with(".expected.json")
            };
            if usable {
                let text = std::fs::read_to_string(&path).unwrap();
                // The importer's expectations wrap the config with its report.
                let value: serde_json::Value = serde_json::from_str(&text).unwrap();
                let text = match value.get("config") {
                    Some(config) => serde_json::to_string_pretty(config).unwrap(),
                    None => text,
                };
                out.push((name, text));
            }
        }
    }
    assert!(out.len() >= 15, "found {} configs", out.len());
    out
}

#[test]
fn without_an_overlay_the_effective_config_is_the_file_config_itself() {
    for (name, text) in repo_configs() {
        let dir = TempDir::new(&name.replace('.', "-"));
        std::fs::write(dir.file(), &text).unwrap();
        let store = match ConfigStore::open(dir.file()) {
            Ok(s) => s,
            Err(e) => panic!("{name}: {e}"),
        };
        let changes = store.overlay_changes();
        let file = store.config();
        if file.streams.iter().any(|s| s.inline_transcode().is_some()) {
            // Inline transcoding (AD-75): the effective config is the lowering of the file,
            // also without an overlay.
            let lowered = gammity_config::inline::lower(&file).config;
            assert_eq!(*store.effective(), *lowered, "{name}");
            assert_eq!(*store.effective_of(&file), *lowered, "{name}");
            assert!(
                gammity_config::diff(&lowered, &store.effective()).is_empty(),
                "{name}"
            );
            assert!(store.effective_state().markers.parts.is_empty(), "{name}");
            continue;
        }
        assert!(Arc::ptr_eq(&store.effective(), &file), "{name}");
        assert!(Arc::ptr_eq(&store.effective_of(&file), &file), "{name}");
        let state = store.effective_state();
        assert!(
            state.markers.streams.is_empty() && state.markers.parts.is_empty(),
            "{name}"
        );
        assert!(
            gammity_config::diff(&file, &store.effective()).is_empty(),
            "{name}"
        );
        // An empty overlay changes nothing and moves nothing.
        assert!(!store.set_overlay(Overlay::default()), "{name}");
        // A reload of a changed file and a mutation keep it that way.
        let mut value: serde_json::Value = serde_json::from_str(&text).unwrap();
        value["settings"]["udp_flush_ms"] = serde_json::json!(3);
        std::fs::write(dir.file(), serde_json::to_string_pretty(&value).unwrap()).unwrap();
        assert!(
            matches!(store.reload(), ReloadOutcome::Changed { .. }),
            "{name}"
        );
        assert!(Arc::ptr_eq(&store.effective(), &store.config()), "{name}");
        let rev = store.revision();
        store
            .apply_mutation(rev.as_str(), |c| {
                c.settings.udp_flush_ms = 4;
                Ok(())
            })
            .unwrap();
        assert!(Arc::ptr_eq(&store.effective(), &store.config()), "{name}");
        assert_eq!(*changes.borrow(), 0, "{name}: the overlay never moved");
    }
}

const BASE: &str = r#"{ "version": 1, "settings": { "config_history": { "keep": 50 } }, "streams": [
    { "id": "a", "inputs": [{ "type": "udp", "id": "in", "address": "239.0.0.1", "port": 1234 }],
      "outputs": [{ "type": "http_ts", "id": "http" }] }
] }"#;

/// A marker that must never reach the file: every derived thing carries it.
const MARK: &str = "derivedmarker";

fn derived_stream(n: u8) -> DerivedStream {
    let stream: Stream = serde_json::from_str(&format!(
        r#"{{ "id": "{MARK}{n}", "name": "{MARK} name",
            "inputs": [{{ "type": "gammity", "id": "link", "from": ["hq"] }}],
            "outputs": [{{ "type": "hls", "id": "hls" }}] }}"#
    ))
    .unwrap();
    DerivedStream {
        stream,
        origin: Origin::link("mirror rule \"all\"", vec!["hq".into()], Some("all".into())),
    }
}

fn derived_output(stream: &str) -> DerivedPart {
    DerivedPart {
        stream: stream.to_owned(),
        part: Part::Output(
            serde_json::from_str(&format!(r#"{{ "type": "preview", "id": "{MARK}" }}"#)).unwrap(),
        ),
        origin: Origin::link("upstream preview", vec!["hq".into()], None),
    }
}

#[derive(Debug, Clone)]
enum Op {
    /// Sets an overlay with `streams` derived streams and maybe a derived output of `a`.
    Overlay { streams: u8, part: bool },
    /// Renames stream `a` through the API.
    Mutate(u8),
    /// Adds a stream through the API.
    AddStream(u8),
    /// Writes the file from outside and reloads it.
    Reload(u8),
}

fn op() -> impl Strategy<Value = Op> {
    prop_oneof![
        (0u8..4, any::<bool>()).prop_map(|(streams, part)| Op::Overlay { streams, part }),
        (0u8..50).prop_map(Op::Mutate),
        (0u8..50).prop_map(Op::AddStream),
        (0u8..50).prop_map(Op::Reload),
    ]
}

fn assert_clean(store: &ConfigStore, dir: &TempDir) {
    let text = std::fs::read_to_string(dir.file()).unwrap();
    assert!(!text.contains(MARK), "the file holds derived data:\n{text}");
    assert!(
        !serde_json::to_string(&*store.config())
            .unwrap()
            .contains(MARK),
        "the file config holds derived data"
    );
    let history = store.history();
    for v in history.list().unwrap() {
        let bytes = history.read(&v).unwrap();
        assert!(
            !String::from_utf8_lossy(&bytes).contains(MARK),
            "version {v:?} holds derived data"
        );
    }
}

proptest! {
    #![proptest_config(ProptestConfig { cases: 24, ..ProptestConfig::default() })]

    #[test]
    fn derived_data_never_reaches_the_file_or_the_history(ops in proptest::collection::vec(op(), 1..12)) {
        let dir = TempDir::new("never");
        std::fs::write(dir.file(), BASE).unwrap();
        let store = ConfigStore::open(dir.file()).unwrap();
        for op in ops {
            match op {
                Op::Overlay { streams, part } => {
                    let mut overlay = Overlay {
                        streams: (0..streams).map(derived_stream).collect(),
                        ..Overlay::default()
                    };
                    if part {
                        overlay.parts.push(derived_output("a"));
                    }
                    store.set_overlay(overlay);
                }
                Op::Mutate(n) => {
                    let rev = store.revision();
                    store
                        .apply_mutation(rev.as_str(), |c: &mut Config| {
                            if let Some(s) = c.streams.iter_mut().find(|s| s.id == "a") {
                                s.name = Some(format!("A {n}"));
                            }
                            Ok(())
                        })
                        .unwrap();
                }
                Op::AddStream(n) => {
                    let rev = store.revision();
                    let _ = store.apply_mutation(rev.as_str(), |c: &mut Config| {
                        let id = format!("extra{n}");
                        if c.stream(&id).is_none() {
                            let mut s = c.streams[0].clone();
                            s.id = id;
                            if let gammity_config::model::Input::Udp(u) = &mut s.inputs[0] {
                                u.port = 2000 + u16::from(n);
                            }
                            c.streams.push(s);
                        }
                        Ok(())
                    });
                }
                Op::Reload(n) => {
                    let mut value: serde_json::Value =
                        serde_json::from_str(&std::fs::read_to_string(dir.file()).unwrap()).unwrap();
                    value["streams"][0]["description"] = serde_json::json!(format!("reload {n}"));
                    std::fs::write(dir.file(), serde_json::to_string_pretty(&value).unwrap()).unwrap();
                    store.reload();
                }
            }
            assert_clean(&store, &dir);
            // The effective config is always the file config merged with the overlay in use.
            let overlay = store.overlay();
            let expected = gammity_config::effective::merge(&store.config(), &overlay);
            prop_assert_eq!(&*store.effective(), &*expected.config);
            if overlay.is_empty() {
                prop_assert!(Arc::ptr_eq(&store.effective(), &store.config()));
            }
        }
    }
}

#[test]
fn an_overlay_change_moves_the_counter_and_a_file_change_keeps_the_overlay() {
    let dir = TempDir::new("counter");
    std::fs::write(dir.file(), BASE).unwrap();
    let store = ConfigStore::open(dir.file()).unwrap();
    let changes = store.overlay_changes();
    let overlay = Overlay {
        streams: vec![derived_stream(1)],
        ..Overlay::default()
    };
    assert!(store.set_overlay(overlay.clone()));
    assert!(!store.set_overlay(overlay), "the same overlay again");
    assert_eq!(*changes.borrow(), 1);
    assert!(store.effective().stream(&format!("{MARK}1")).is_some());
    assert!(store.config().stream(&format!("{MARK}1")).is_none());
    // A mutation recomputes the effective config with the overlay in use.
    let rev = store.revision();
    store
        .apply_mutation(rev.as_str(), |c| {
            c.streams[0].name = Some("Renamed".into());
            Ok(())
        })
        .unwrap();
    let effective = store.effective();
    assert_eq!(effective.streams[0].name.as_deref(), Some("Renamed"));
    assert!(effective.stream(&format!("{MARK}1")).is_some());
    assert_eq!(
        *changes.borrow(),
        1,
        "a file change is not an overlay change"
    );
    assert_clean(&store, &dir);
}

#[test]
fn an_overlay_derived_from_an_older_file_is_refused() {
    let dir = TempDir::new("cas");
    std::fs::write(dir.file(), BASE).unwrap();
    let store = ConfigStore::open(dir.file()).unwrap();
    let base = store.config();
    let rev = store.revision();
    store
        .apply_mutation(rev.as_str(), |c| {
            c.streams[0].name = Some("Moved".into());
            Ok(())
        })
        .unwrap();
    let overlay = Overlay {
        streams: vec![derived_stream(1)],
        ..Overlay::default()
    };
    assert_eq!(store.set_overlay_for(&base, overlay.clone()), None);
    assert!(store.overlay().is_empty());
    assert_eq!(store.set_overlay_for(&store.config(), overlay), Some(true));
}
