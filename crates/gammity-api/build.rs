//! Makes sure `ui/dist/index.html` exists so `cargo build` works without npm.
//!
//! Cargo never calls npm: the real UI is built separately (`npm run build` in `ui/`).
//! When the UI has not been built, a minimal placeholder page is written instead.

use std::{fs, path::PathBuf};

const PLACEHOLDER: &str = r#"<!doctype html>
<html lang="nl">
<head>
<meta charset="utf-8">
<title>gammity</title>
</head>
<body>
<p>gammity &mdash; UI niet gebouwd, draai npm run build in ui/</p>
</body>
</html>
"#;

fn main() {
    let manifest_dir =
        PathBuf::from(std::env::var_os("CARGO_MANIFEST_DIR").expect("CARGO_MANIFEST_DIR"));
    let dist = manifest_dir.join("../../ui/dist");
    let index = dist.join("index.html");

    println!("cargo:rerun-if-changed=build.rs");
    // Re-run when the UI output changes (directory mtime is scanned recursively by cargo)
    // or when index.html disappears.
    println!("cargo:rerun-if-changed=../../ui/dist");
    println!("cargo:rerun-if-changed=../../ui/dist/index.html");

    if !index.exists() {
        fs::create_dir_all(&dist).expect("create ui/dist");
        fs::write(&index, PLACEHOLDER).expect("write placeholder ui/dist/index.html");
    }
}
