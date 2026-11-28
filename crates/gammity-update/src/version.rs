//! Release versions: tags are `vX.Y.Z` (optionally with a pre-release suffix), compared as
//! semantic versions.

use std::cmp::Ordering;

use semver::Version;

use crate::{Result, UpdateError};

/// Parses `vX.Y.Z` or `X.Y.Z` (with optional pre-release and build metadata).
///
/// # Errors
///
/// [`UpdateError::Invalid`] for anything else.
pub fn parse_version(tag: &str) -> Result<Version> {
    let trimmed = tag.trim();
    let bare = trimmed.strip_prefix('v').unwrap_or(trimmed);
    Version::parse(bare)
        .map_err(|e| UpdateError::Invalid(format!("'{tag}' is not a version (vX.Y.Z): {e}")))
}

/// How a release relates to the running version.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Comparison {
    /// The release is newer.
    Newer,
    /// Same version.
    Same,
    /// The release is older (a downgrade).
    Older,
}

/// Compares `release` with `running` by semantic-version precedence (build metadata is
/// ignored, a pre-release sorts before its release).
#[must_use]
pub fn compare(running: &Version, release: &Version) -> Comparison {
    match release.cmp_precedence(running) {
        Ordering::Greater => Comparison::Newer,
        Ordering::Equal => Comparison::Same,
        Ordering::Less => Comparison::Older,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn v(s: &str) -> Version {
        parse_version(s).expect("version")
    }

    #[test]
    fn parses_tags() {
        assert_eq!(v("v1.2.3"), Version::new(1, 2, 3));
        assert_eq!(v("1.2.3"), Version::new(1, 2, 3));
        assert_eq!(v(" v0.10.0 "), Version::new(0, 10, 0));
        assert_eq!(v("v1.0.0-rc.1").pre.as_str(), "rc.1");
        assert!(parse_version("v1.2").is_err());
        assert!(parse_version("latest").is_err());
        assert!(parse_version("vv1.2.3").is_err());
        assert!(parse_version("").is_err());
    }

    #[test]
    fn semver_order() {
        assert_eq!(compare(&v("0.1.0"), &v("0.2.0")), Comparison::Newer);
        assert_eq!(compare(&v("0.9.0"), &v("0.10.0")), Comparison::Newer);
        assert_eq!(compare(&v("1.2.3"), &v("1.2.3")), Comparison::Same);
        assert_eq!(compare(&v("1.2.3"), &v("1.2.3+build.5")), Comparison::Same);
        assert_eq!(compare(&v("1.2.3"), &v("1.2.2")), Comparison::Older);
        assert_eq!(compare(&v("1.0.0-rc.1"), &v("1.0.0")), Comparison::Newer);
        assert_eq!(compare(&v("1.0.0"), &v("1.0.0-rc.2")), Comparison::Older);
        assert_eq!(
            compare(&v("1.0.0-rc.1"), &v("1.0.0-rc.2")),
            Comparison::Newer
        );
        assert_eq!(compare(&v("2.0.0"), &v("10.0.0")), Comparison::Newer);
    }
}
