//! Guard: internal planning references ("task 15.6", "AD-48", "package 13.13b.3") must never
//! appear in text users see: the JSON schemas (dashboard field descriptions), the generated UI
//! types, the allow-list table of the dashboard, the strings of the UI sources and the
//! operator-facing docs. Code comments in the UI and Rust sources may keep them.

use std::fs;
use std::path::{Path, PathBuf};

fn root() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("../..")
}

fn is_word(b: u8) -> bool {
    b.is_ascii_alphanumeric() || b == b'_'
}

fn snippet(s: &str, n: usize) -> &str {
    let mut end = s.len().min(n);
    while !s.is_char_boundary(end) {
        end -= 1;
    }
    &s[..end]
}

/// Matches `\b(task\s+\d|AD-\d|package\s+\d+\.\d)` (the reference forms; any suffix follows).
fn find_ref(line: &str) -> Option<&str> {
    let b = line.as_bytes();
    for i in 0..b.len() {
        if !line.is_char_boundary(i) {
            continue;
        }
        if i > 0 && is_word(b[i - 1]) {
            continue;
        }
        let rest = &line[i..];
        if let Some(r) = rest.strip_prefix("AD-")
            && r.starts_with(|c: char| c.is_ascii_digit())
        {
            return Some(snippet(rest, 12));
        }
        for (word, dotted) in [("task", false), ("package", true)] {
            if let Some(r) = rest.strip_prefix(word) {
                let t = r.trim_start();
                if t.len() < r.len() && t.starts_with(|c: char| c.is_ascii_digit()) {
                    let digits: String = t.chars().take_while(char::is_ascii_digit).collect();
                    if !dotted || t[digits.len()..].starts_with('.') {
                        return Some(snippet(rest, 16));
                    }
                }
            }
        }
    }
    None
}

/// A line that is only a code comment (UI sources): not user-visible.
fn is_comment(line: &str) -> bool {
    let t = line.trim_start();
    t.starts_with("//") || t.starts_with("/*") || t.starts_with('*') || t.starts_with("<!--")
}

fn collect(dir: &Path, exts: &[&str], skip: &[&str], out: &mut Vec<PathBuf>) {
    let Ok(rd) = fs::read_dir(dir) else { return };
    for e in rd.flatten() {
        let p = e.path();
        let name = e.file_name().to_string_lossy().into_owned();
        if p.is_dir() {
            if !skip.contains(&name.as_str()) {
                collect(&p, exts, skip, out);
            }
        } else if p
            .extension()
            .is_some_and(|x| exts.contains(&x.to_string_lossy().as_ref()))
        {
            out.push(p);
        }
    }
}

fn scan(files: &[PathBuf], skip_comments: bool, hits: &mut Vec<String>) {
    for f in files {
        let text = fs::read_to_string(f).unwrap_or_default();
        for (n, line) in text.lines().enumerate() {
            if skip_comments && is_comment(line) {
                continue;
            }
            if let Some(m) = find_ref(line) {
                let rel = f.strip_prefix(root()).unwrap_or(f);
                hits.push(format!("{}:{}: {m}", rel.display(), n + 1));
            }
        }
    }
}

#[test]
fn no_internal_references_in_user_facing_text() {
    let r = root();
    let mut hits = Vec::new();

    // Schemas and the generated or exported tables: no exceptions, comments included.
    let strict: Vec<PathBuf> = [
        "schema/gammity.schema.json",
        "schema/gammity-api.schema.json",
        "ui/src/lib/api-types.ts",
        "ui/src/lib/config-types.ts",
        "ui/src/lib/transcode/extra-args.json",
    ]
    .iter()
    .map(|p| r.join(p))
    .collect();
    scan(&strict, false, &mut hits);

    // UI sources: strings, labels and templates (code comments are skipped).
    let mut ui = Vec::new();
    collect(
        &r.join("ui/src"),
        &["ts", "svelte", "json"],
        &["node_modules"],
        &mut ui,
    );
    ui.retain(|p| !strict.contains(p));
    scan(&ui, true, &mut hits);

    // Operator-facing docs (the design notes in docs/decisions and docs/research are internal).
    let mut docs = Vec::new();
    collect(
        &r.join("docs"),
        &["md"],
        &["decisions", "research"],
        &mut docs,
    );
    scan(&docs, false, &mut hits);

    assert!(
        hits.is_empty(),
        "internal planning references in user-facing text; rewrite them in plain words:\n{}",
        hits.join("\n")
    );
}
