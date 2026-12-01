//! The dashboard checks `extra_args` with a JSON copy of the allow-list; it must match the Rust
//! table byte for byte.

use std::path::PathBuf;

#[test]
fn checked_in_extra_args_table_is_up_to_date() {
    let path = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("../../ui/src/lib/transcode/extra-args.json");
    let on_disk = std::fs::read_to_string(&path)
        .unwrap_or_else(|e| panic!("cannot read {}: {e}", path.display()));
    assert!(
        on_disk == gammity_config::extra_args::table_json_pretty(),
        "ui/src/lib/transcode/extra-args.json is out of date. Regenerate it with:\n    \
         cargo run -p gammity -- schema --extra-args > ui/src/lib/transcode/extra-args.json"
    );
}

#[test]
fn the_docs_list_every_allowed_option_and_key() {
    use gammity_config::extra_args::{OPTIONS, ParamList};
    let docs = std::fs::read_to_string(
        PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../docs/transcoding.md"),
    )
    .unwrap();
    for o in OPTIONS {
        assert!(
            docs.contains(&format!("`-{}`", o.name)),
            "docs/transcoding.md does not list -{}",
            o.name
        );
    }
    for list in [ParamList::X264, ParamList::X265, ParamList::Svtav1] {
        for k in list.keys() {
            assert!(
                docs.contains(&format!("`{}`", k.name)),
                "docs/transcoding.md does not list the {} key {}",
                list.option(),
                k.name
            );
        }
        for (k, _) in list.owned() {
            assert!(
                docs.contains(&format!("`{k}`")),
                "docs/transcoding.md does not name the owned {} key {k}",
                list.option()
            );
        }
    }
}
