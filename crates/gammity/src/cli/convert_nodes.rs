//! `gammity config convert-nodes`: write the other servers of a config in the `nodes`
//! spelling.
//!
//! Prints what would change as a unified diff; with `--write` the file is replaced atomically
//! and the old one is kept as `<name>.bak`. Before anything is written the converted config
//! must load and resolve to the same machinery as the original
//! ([`gammity_config::nodes::resolves_equal`]). Secrets are moved as written and hidden in
//! the diff.

use std::path::{Path, PathBuf};
use std::process::ExitCode;

use gammity::docs;
use gammity::term::{self, Level, Style};
use gammity_config::nodes::{Moved, Note, convert_counted, resolves_equal};
use gammity_config::{document, load_value, write};
use serde_json::Value;

use super::{ops, print_config_error, service, textdiff};

/// What `gammity config convert-nodes` was asked to do.
#[derive(Debug)]
pub struct Options {
    /// The config file (default: the one of the systemd unit, else the default location).
    pub config: Option<PathBuf>,
    /// Write the converted file (keeping `<name>.bak`) instead of only printing the diff.
    pub write: bool,
}

/// Exit code 0: converted (or nothing to convert); 1: the config could not be read, does not
/// load, or the conversion could not be proven lossless or written.
pub fn run(options: &Options) -> ExitCode {
    match convert(options) {
        Ok(()) => ExitCode::SUCCESS,
        Err(message) => {
            eprintln!("error: {message}");
            ExitCode::FAILURE
        }
    }
}

/// The file to convert: `-c`, else the config of the unit, else the default location.
fn pick(flag: Option<&Path>) -> Result<PathBuf, String> {
    if let Some(path) = flag {
        return Ok(path.to_owned());
    }
    if let Some(path) = ops::unit_config() {
        return Ok(path);
    }
    let default = Path::new(service::DEFAULT_CONFIG);
    if default.is_file() {
        return Ok(default.to_owned());
    }
    Err(format!(
        "no gammity config found (looked at the systemd unit and {}); give it with -c <PATH>",
        service::DEFAULT_CONFIG
    ))
}

fn convert(options: &Options) -> Result<(), String> {
    let path = pick(options.config.as_deref())?;
    let original = std::fs::read(&path).map_err(|e| format!("{}: {e}", path.display()))?;
    let doc: Value = serde_json::from_slice(&original)
        .map_err(|e| format!("{}: not valid JSON: {e}", path.display()))?;
    let before = match load_value(&doc) {
        Ok(loaded) => loaded.config,
        Err(err) => {
            print_config_error(&err);
            return Err(format!(
                "{}: the config does not load; fix that first (gammity check {})",
                path.display(),
                path.display()
            ));
        }
    };
    if options.write && !before.settings.config_writable {
        return Err(format!(
            "{}: the configuration is read-only (settings.config_writable: false); convert a copy \
             and put it in place by hand",
            path.display()
        ));
    }
    let (converted, notes, moved) = convert_counted(&doc);
    let style = Style::detect();
    if moved.is_empty() {
        print!("{}", render_nothing(style, &path, &notes));
        return Ok(());
    }
    // The promise of the conversion, checked on this very file before anything is written.
    let after = match load_value(&converted) {
        Ok(loaded) => loaded.config,
        Err(err) => {
            print_config_error(&err);
            return Err("the converted config does not load; nothing was written".to_owned());
        }
    };
    if !resolves_equal(&before, &after) {
        return Err(
            "the converted config would not resolve to the same servers as the current one; \
             nothing was written (this is a bug in gammity, please report it)"
                .to_owned(),
        );
    }
    print!(
        "{}",
        render(
            style,
            &path,
            &doc,
            &converted,
            &notes,
            moved,
            &original,
            options.write
        )
    );
    if !options.write {
        return Ok(());
    }
    let text = document::to_text(&converted);
    match write::write_atomic_if_unchanged(&path, text.as_bytes(), &original) {
        Ok(true) => {}
        Ok(false) => {
            return Err(format!(
                "{}: the file changed while it was converted; nothing was written, run the command again",
                path.display()
            ));
        }
        Err(e) => return Err(format!("{}: {e}", path.display())),
    }
    print!("{}", render_written(style, &path));
    Ok(())
}

/// The part of a title and the path every report starts with.
fn head(style: Style, path: &Path) -> String {
    let mut out = term::title(style, "gammity config convert-nodes");
    out.push_str(&format!("  {}\n\n", style.dim(&path.display().to_string())));
    out
}

/// The notes of what stays, as a block.
fn stays(style: Style, notes: &[Note]) -> String {
    if notes.is_empty() {
        return String::new();
    }
    let mut out = format!("\n{}", term::heading(style, "Stays as it is"));
    for note in notes {
        out.push_str(&term::line(
            style,
            Level::Info,
            &format!("{}: {}", note.path, note.message),
        ));
    }
    out
}

fn render_nothing(style: Style, path: &Path, notes: &[Note]) -> String {
    let mut out = head(style, path);
    out.push_str(&term::summary(
        style,
        Level::Ok,
        &["nothing to convert".to_owned()],
    ));
    out.push_str(&term::detail(
        style,
        "no entries of link.upstreams, link.peers, cluster.nodes or ui.servers to move",
    ));
    out.push_str(&stays(style, notes));
    out
}

/// "2 upstreams", "1 downstream", ... for what was made.
fn parts(moved: Moved) -> Vec<String> {
    let n = moved.nodes();
    let mut parts = vec![format!(
        "{n} {} nodes",
        if n == 1 {
            "entry becomes"
        } else {
            "entries become"
        }
    )];
    for (n, singular, plural) in [
        (moved.upstreams, "upstream", "upstreams"),
        (moved.downstreams, "downstream", "downstreams"),
        (moved.neighbors, "neighbor", "neighbors"),
        (moved.managed, "managed", "managed"),
    ] {
        if n > 0 {
            parts.push(format!("{n} {}", if n == 1 { singular } else { plural }));
        }
    }
    if moved.manage > 0 {
        parts.push(term::count(moved.manage, "dashboard access"));
    }
    if moved.takes > 0 {
        parts.push(term::count(moved.takes, "take"));
    }
    parts
}

#[allow(clippy::too_many_arguments)]
fn render(
    style: Style,
    path: &Path,
    doc: &Value,
    converted: &Value,
    notes: &[Note],
    moved: Moved,
    original: &[u8],
    write: bool,
) -> String {
    let mut out = head(style, path);
    out.push_str(&term::summary(style, Level::Ok, &parts(moved)));
    out.push_str(&term::detail(
        style,
        "checked: the converted config resolves to the same upstreams, peers, mirror rules, cluster nodes and dashboard servers",
    ));
    out.push_str(&stays(style, notes));
    // Both sides in the layout gammity writes, secrets hidden: the diff shows what moved.
    let (old, new) = (shown(doc), shown(converted));
    out.push_str(&format!("\n{}", term::heading(style, "Changes")));
    if String::from_utf8_lossy(original) != document::to_text(doc) {
        out.push_str(&term::detail(
            style,
            "both sides are shown in gammity's own layout; --write rewrites the file in it",
        ));
    }
    out.push('\n');
    out.push_str(&diff(style, path, &old, &new));
    if write {
        return out;
    }
    out.push_str(&format!(
        "\n  Nothing was written. Run it again with --write to apply this; the current file is kept as {}.\n",
        write::backup_path(path).display()
    ));
    out.push_str(&format!("  {}\n", docs::line(style, docs::CONVERT_NODES)));
    out
}

fn render_written(style: Style, path: &Path) -> String {
    let mut out = String::from("\n");
    out.push_str(&term::line(
        style,
        Level::Ok,
        &format!("written to {}", path.display()),
    ));
    out.push_str(&term::detail(
        style,
        &format!("the old file is {}", write::backup_path(path).display()),
    ));
    out.push_str(&term::detail(
        style,
        &format!(
            "a running gammity re-reads the file on its own; gammity check {} tells how it reads",
            path.display()
        ),
    ));
    out
}

/// The document as text with its secrets hidden.
fn shown(doc: &Value) -> String {
    let mut hidden = doc.clone();
    gammity_config::redact::redact(&mut hidden);
    document::to_text(&hidden)
}

/// A unified diff in colour, three lines of context.
fn diff(style: Style, path: &Path, old: &str, new: &str) -> String {
    let name = path.display();
    let mut out = format!(
        "  {}\n  {}\n",
        style.bold(&format!("--- {name}")),
        style.bold(&format!("+++ {name} (converted)"))
    );
    for hunk in textdiff::hunks(old, new, 3) {
        out.push_str(&format!("  {}\n", style.hunk(&hunk.header())));
        for (tag, line) in &hunk.lines {
            out.push_str(&match tag {
                textdiff::Tag::Keep => format!("   {line}\n"),
                textdiff::Tag::Del => format!("  {}\n", style.removed(&format!("-{line}"))),
                textdiff::Tag::Add => format!("  {}\n", style.added(&format!("+{line}"))),
            });
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn the_report_names_what_moved_in_words() {
        let moved = Moved {
            upstreams: 2,
            downstreams: 1,
            neighbors: 0,
            managed: 1,
            manage: 1,
            takes: 1,
        };
        assert_eq!(
            parts(moved),
            [
                "4 entries become nodes",
                "2 upstreams",
                "1 downstream",
                "1 managed",
                "1 dashboard access",
                "1 take"
            ]
        );
        let one = Moved {
            upstreams: 1,
            ..Moved::default()
        };
        assert_eq!(parts(one)[0], "1 entry becomes nodes");
    }

    #[test]
    fn the_diff_hides_secrets_and_shows_what_moved() {
        let doc = json!({
            "link": { "upstreams": [{ "id": "a", "url": "https://a.example.net:8443", "peer": "me",
                                      "key": "literal-secret-key-0123456789abcdef0123" }] }
        });
        let (converted, _, _) = convert_counted(&doc);
        let text = diff(
            Style::plain(),
            Path::new("g.json"),
            &shown(&doc),
            &shown(&converted),
        );
        assert!(!text.contains("literal-secret-key"), "{text}");
        assert!(text.contains("+++ g.json (converted)"), "{text}");
        assert!(text.contains("-    \"upstreams\": ["), "{text}");
        assert!(text.contains("+  \"nodes\": ["), "{text}");
        assert!(!text.contains('\x1b'));
    }
}
