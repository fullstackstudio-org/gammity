//! Self-update for gammity.
//!
//! The chain of trust of an update:
//!
//! 1. the release is looked up with the GitHub releases API (HTTPS, rustls);
//! 2. `SHA256SUMS.minisig` must be a valid minisign signature of `SHA256SUMS` made with the
//!    release key embedded in this binary ([`RELEASE_PUBLIC_KEY`], `packaging/minisign.pub`),
//!    and its trusted comment must name the expected tag;
//! 3. the SHA-256 of the downloaded tarball must match its line in `SHA256SUMS`;
//! 4. the binary taken from the tarball must answer `version` with the expected version;
//! 5. only then the running executable is replaced atomically (the previous one is kept as
//!    `<path>.old` for [`install::rollback`]).
//!
//! Any mismatch refuses the update. Nothing here installs anything on its own: the server only
//! uses [`github::GitHub::latest`] for the dashboard notice.

pub mod github;
pub mod health;
pub mod install;
pub mod request;
pub mod status;
pub mod sums;
pub mod systemd;
pub mod tarball;
#[cfg(any(test, feature = "test-util"))]
pub mod testkit;
pub mod verify;
pub mod version;

use std::path::PathBuf;

pub use github::{Asset, GitHub, Release};
pub use version::{Comparison, compare, parse_version};

/// The GitHub repository releases come from (`owner/name`).
pub const DEFAULT_REPO: &str = "fullstackstudio-org/gammity";

/// The GitHub API.
pub const DEFAULT_API_URL: &str = "https://api.github.com";

/// Environment variable that overrides [`DEFAULT_REPO`] (for testing).
pub const ENV_REPO: &str = "GAMMITY_UPDATE_REPO";

/// Environment variable that overrides [`DEFAULT_API_URL`] (for testing against a fake GitHub;
/// plain `http://` is only accepted for loopback addresses).
pub const ENV_API_URL: &str = "GAMMITY_UPDATE_API_URL";

/// Optional GitHub token, only sent to the API (higher rate limits).
pub const ENV_TOKEN: &str = "GITHUB_TOKEN";

/// The minisign public key that signs `SHA256SUMS` of every release.
#[cfg(not(feature = "test-release-key"))]
pub const RELEASE_PUBLIC_KEY: &str = include_str!("../../../packaging/minisign.pub");

/// TEST ONLY: with the `test-release-key` feature the binary trusts the public half of
/// [`testkit::TestKey::new`] instead of the release key, so end-to-end tests can install
/// locally signed fake releases. Release builds never enable it (the release workflow checks
/// that the published binaries do not contain this key).
#[cfg(feature = "test-release-key")]
pub const RELEASE_PUBLIC_KEY: &str = TEST_PUBLIC_KEY;

/// The public half of the fixed-seed test key ([`testkit::TestKey::new`]); its comment line is
/// what the release workflow searches for.
pub const TEST_PUBLIC_KEY: &str = "untrusted comment: TEST ONLY minisign public key\nRWRURVNUS0VZB+pKbGPinFIKvvVQexMuxfmVR3auvr57kkIe6mkURtIs\n";

/// Whether this build trusts the test key instead of the release key.
pub const TRUSTS_TEST_KEY: bool = cfg!(feature = "test-release-key");

/// Name of the checksum file of a release.
pub const SUMS_NAME: &str = "SHA256SUMS";

/// Name of the signature of [`SUMS_NAME`].
pub const SIG_NAME: &str = "SHA256SUMS.minisig";

/// Everything that can go wrong while checking, downloading, verifying or installing.
#[derive(Debug, thiserror::Error)]
pub enum UpdateError {
    /// Self-update is only built for Linux on x86_64 and aarch64.
    #[error(
        "self-update is not supported on this platform ({0}); it is only available for the Linux x86_64 and aarch64 builds"
    )]
    UnsupportedPlatform(String),
    /// A setting or argument is not valid.
    #[error("{0}")]
    Invalid(String),
    /// A network request failed.
    #[error("{0}")]
    Http(String),
    /// The release or one of its files does not exist.
    #[error("{0}")]
    NotFound(String),
    /// The signature, checksum or binary did not verify.
    #[error("verification failed: {0}")]
    Verification(String),
    /// The directory of the executable is not writable.
    #[error(
        "cannot write to {}: {reason}; run the update as root (for example `sudo gammity update`)",
        dir.display()
    )]
    NotWritable {
        /// Directory of the executable.
        dir: PathBuf,
        /// What the operating system said.
        reason: String,
    },
    /// Another file system or process error.
    #[error("{0}")]
    Io(String),
}

/// Result type of this crate.
pub type Result<T, E = UpdateError> = std::result::Result<T, E>;

/// The architecture name used in release asset names for the running platform, or an error
/// on platforms without release builds.
///
/// # Errors
///
/// [`UpdateError::UnsupportedPlatform`] outside Linux x86_64/aarch64.
pub fn release_arch() -> Result<&'static str> {
    release_arch_for(std::env::consts::OS, std::env::consts::ARCH)
}

/// [`release_arch`] for a given OS and architecture (testable).
///
/// # Errors
///
/// [`UpdateError::UnsupportedPlatform`] outside Linux x86_64/aarch64.
pub fn release_arch_for(os: &str, arch: &str) -> Result<&'static str> {
    match (os, arch) {
        ("linux", "x86_64") => Ok("x86_64"),
        ("linux", "aarch64") => Ok("aarch64"),
        _ => Err(UpdateError::UnsupportedPlatform(format!("{os}/{arch}"))),
    }
}

/// Name of the release tarball for `version` (without the `v`) and `arch`.
#[must_use]
pub fn tarball_name(version: &semver::Version, arch: &str) -> String {
    format!("gammity-{version}-{arch}-linux-musl.tar.gz")
}

/// Path of the binary inside the tarball.
#[must_use]
pub fn binary_path_in_tarball(version: &semver::Version, arch: &str) -> String {
    format!("gammity-{version}-{arch}-linux-musl/gammity")
}

/// Asset selection of a release for one architecture.
#[derive(Debug, Clone)]
pub struct SelectedAssets<'a> {
    /// The tarball.
    pub tarball: &'a Asset,
    /// `SHA256SUMS`.
    pub sums: &'a Asset,
    /// `SHA256SUMS.minisig`.
    pub signature: &'a Asset,
}

/// Picks the tarball for `arch`, `SHA256SUMS` and its signature from a release.
///
/// # Errors
///
/// [`UpdateError::NotFound`] when one of them is missing (a release without a signature is
/// never installed).
pub fn select_assets<'a>(
    release: &'a Release,
    version: &semver::Version,
    arch: &str,
) -> Result<SelectedAssets<'a>> {
    let find = |name: &str| {
        release
            .assets
            .iter()
            .find(|a| a.name == name)
            .ok_or_else(|| {
                UpdateError::NotFound(format!("release {} has no asset {name}", release.tag_name))
            })
    };
    Ok(SelectedAssets {
        tarball: find(&tarball_name(version, arch))?,
        sums: find(SUMS_NAME)?,
        signature: find(SIG_NAME)?,
    })
}

/// Size limits of the downloads.
const MAX_SIG_BYTES: u64 = 16 * 1024;
const MAX_SUMS_BYTES: u64 = 1024 * 1024;
const MAX_TARBALL_BYTES: u64 = 512 * 1024 * 1024;
const MAX_BINARY_BYTES: u64 = 1024 * 1024 * 1024;

/// A release binary that passed the signature and checksum checks.
#[derive(Debug)]
pub struct VerifiedBinary {
    /// Version of the release.
    pub version: semver::Version,
    /// The executable.
    pub bytes: Vec<u8>,
}

/// Downloads the release assets for `arch` and verifies them against `public_key` (the text of
/// a minisign public key file or its base64 line): signature of `SHA256SUMS` (with the tag in
/// the trusted comment), then the tarball checksum. Returns the extracted binary.
///
/// # Errors
///
/// Any [`UpdateError`]; a failed check is [`UpdateError::Verification`].
pub async fn download_verified(
    github: &GitHub,
    release: &Release,
    arch: &str,
    public_key: &str,
) -> Result<VerifiedBinary> {
    download_verified_with(github, release, arch, public_key, |_| {}).await
}

/// The steps [`download_verified_with`] reports.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Stage {
    /// Downloading the signature, the checksums and the tarball.
    Downloading,
    /// Checking the signature and the checksum.
    Verifying,
}

/// [`download_verified`] that calls `progress` when it starts downloading and when it starts
/// verifying.
///
/// # Errors
///
/// Any [`UpdateError`]; a failed check is [`UpdateError::Verification`].
pub async fn download_verified_with(
    github: &GitHub,
    release: &Release,
    arch: &str,
    public_key: &str,
    mut progress: impl FnMut(Stage),
) -> Result<VerifiedBinary> {
    let version = parse_version(&release.tag_name)?;
    let assets = select_assets(release, &version, arch)?;
    progress(Stage::Downloading);
    let sig = github
        .download(&assets.signature.browser_download_url, MAX_SIG_BYTES)
        .await?;
    let sums = github
        .download(&assets.sums.browser_download_url, MAX_SUMS_BYTES)
        .await?;
    let sig = String::from_utf8(sig)
        .map_err(|_| UpdateError::Verification(format!("{SIG_NAME} is not text")))?;
    progress(Stage::Verifying);
    verify::verify_signature(&sums, &sig, public_key, &release.tag_name)?;
    let sums = sums::parse(&sums)?;
    let expected = sums.get(&assets.tarball.name).ok_or_else(|| {
        UpdateError::Verification(format!(
            "{SUMS_NAME} has no checksum for {}",
            assets.tarball.name
        ))
    })?;
    if assets.tarball.size > MAX_TARBALL_BYTES {
        return Err(UpdateError::Invalid(format!(
            "{} is larger than {MAX_TARBALL_BYTES} bytes",
            assets.tarball.name
        )));
    }
    let tarball = github
        .download(&assets.tarball.browser_download_url, MAX_TARBALL_BYTES)
        .await?;
    verify::verify_sha256(&tarball, expected, &assets.tarball.name)?;
    let bytes = tarball::extract_file(
        &tarball,
        &binary_path_in_tarball(&version, arch),
        MAX_BINARY_BYTES,
    )?;
    Ok(VerifiedBinary { version, bytes })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn arch_selection() {
        assert_eq!(release_arch_for("linux", "x86_64").ok(), Some("x86_64"));
        assert_eq!(release_arch_for("linux", "aarch64").ok(), Some("aarch64"));
        assert!(matches!(
            release_arch_for("macos", "aarch64"),
            Err(UpdateError::UnsupportedPlatform(_))
        ));
        assert!(release_arch_for("linux", "riscv64").is_err());
    }

    fn asset(name: &str) -> Asset {
        Asset {
            name: name.to_owned(),
            browser_download_url: format!("https://example.invalid/{name}"),
            size: 1,
        }
    }

    #[test]
    fn asset_selection() {
        let release = Release {
            tag_name: "v1.2.3".to_owned(),
            html_url: String::new(),
            prerelease: false,
            draft: false,
            assets: vec![
                asset("gammity-1.2.3-x86_64-linux-musl.tar.gz"),
                asset("gammity-1.2.3-aarch64-linux-musl.tar.gz"),
                asset("gammity-x86_64-linux-musl"),
                asset("SHA256SUMS"),
                asset("SHA256SUMS.minisig"),
            ],
            body: None,
        };
        let v = parse_version("v1.2.3").expect("version");
        let a = select_assets(&release, &v, "aarch64").expect("assets");
        assert_eq!(a.tarball.name, "gammity-1.2.3-aarch64-linux-musl.tar.gz");
        assert_eq!(a.sums.name, "SHA256SUMS");
        assert_eq!(a.signature.name, "SHA256SUMS.minisig");
        assert_eq!(
            binary_path_in_tarball(&v, "aarch64"),
            "gammity-1.2.3-aarch64-linux-musl/gammity"
        );

        // No signature: never installable.
        let mut unsigned = release.clone();
        unsigned.assets.retain(|a| a.name != "SHA256SUMS.minisig");
        assert!(matches!(
            select_assets(&unsigned, &v, "x86_64"),
            Err(UpdateError::NotFound(_))
        ));
        assert!(select_assets(&release, &v, "riscv64").is_err());
    }

    #[test]
    fn embedded_release_key_parses() {
        assert!(minisign_verify::PublicKey::decode(RELEASE_PUBLIC_KEY.trim()).is_ok());
        #[cfg(not(feature = "test-release-key"))]
        assert!(RELEASE_PUBLIC_KEY.contains("1E578F6EED39E21A"));
        assert_eq!(TRUSTS_TEST_KEY, RELEASE_PUBLIC_KEY == TEST_PUBLIC_KEY);
    }

    #[test]
    fn test_public_key_matches_the_test_kit() {
        assert_eq!(TEST_PUBLIC_KEY, testkit::TestKey::new().public_key());
        assert!(minisign_verify::PublicKey::decode(TEST_PUBLIC_KEY.trim()).is_ok());
    }
}
