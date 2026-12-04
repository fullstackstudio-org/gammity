//! What `gammity version` prints: the version and where the binary came from.

use crate::term::Style;

/// The build of this binary.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Info<'a> {
    /// Version from `Cargo.toml`.
    pub version: &'a str,
    /// Git commit (`-dirty` when the tree had changes), or `unknown`.
    pub commit: &'a str,
    /// Build date, `YYYY-MM-DD` (UTC).
    pub date: &'a str,
    /// Rust target triple.
    pub target: &'a str,
}

impl Info<'static> {
    /// The running binary.
    #[must_use]
    pub const fn current() -> Self {
        Self {
            version: env!("CARGO_PKG_VERSION"),
            commit: env!("GAMMITY_BUILD_COMMIT"),
            date: env!("GAMMITY_BUILD_DATE"),
            target: env!("GAMMITY_BUILD_TARGET"),
        }
    }
}

/// The text of `gammity version`. The first line is always `gammity <version>`: other tools
/// read the version from it (`gammity status`, the update check of a downloaded binary).
///
/// Without `details` it is that line only. The updater of 0.7.0 and older compares the whole
/// output of `<new binary> version` (stdout is a pipe there) with `gammity <version>`, so the
/// plain text must stay a single line for those servers to be able to update.
#[must_use]
pub fn render(style: Style, info: &Info<'_>, details: bool) -> String {
    let rows = [
        ("commit", info.commit),
        ("built", info.date),
        ("target", info.target),
    ];
    let mut out = format!("gammity {}\n", info.version);
    if style.fancy {
        out = format!("{} {}\n", style.bold("gammity"), style.bold(info.version));
    }
    if !details {
        return out;
    }
    for (label, value) in rows {
        out.push_str(&format!(
            "  {}  {value}\n",
            style.dim(&format!("{label:<6}"))
        ));
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    const INFO: Info<'static> = Info {
        version: "0.7.0",
        commit: "0123456789ab",
        date: "2026-12-03",
        target: "x86_64-unknown-linux-musl",
    };

    #[test]
    fn plain_output_starts_with_name_and_version() {
        let text = render(Style::plain(), &INFO, true);
        assert_eq!(
            text,
            "gammity 0.7.0\n  commit  0123456789ab\n  built   2026-12-03\n  target  x86_64-unknown-linux-musl\n"
        );
        assert!(!text.contains('\x1b'));
        // The second word of the first line is the version.
        assert_eq!(text.split_whitespace().nth(1), Some("0.7.0"));
    }

    #[test]
    fn without_details_it_is_one_line_that_older_updaters_accept() {
        assert_eq!(render(Style::plain(), &INFO, false), "gammity 0.7.0\n");
    }

    #[test]
    fn a_terminal_gets_colours() {
        let text = render(Style::fancy(), &INFO, true);
        assert!(text.contains('\x1b'));
    }

    #[test]
    fn the_running_binary_has_a_build() {
        let now = Info::current();
        assert_eq!(now.version, env!("CARGO_PKG_VERSION"));
        assert_eq!(now.date.len(), 10);
        assert!(!now.target.is_empty());
    }
}
