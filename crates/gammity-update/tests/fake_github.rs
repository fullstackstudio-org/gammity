//! The whole update path against a local fake GitHub: release lookup, signed `SHA256SUMS`,
//! tarball download, verification and atomic install, plus the tampering cases.
#![cfg(unix)]
#![allow(clippy::unwrap_used, clippy::expect_used)]

use std::collections::HashMap;
use std::fs;
use std::os::unix::fs::PermissionsExt;
use std::path::PathBuf;
use std::sync::Arc;

use axum::Router;
use axum::extract::{Path, State};
use axum::http::StatusCode;
use axum::response::{IntoResponse, Response};
use axum::routing::get;
use gammity_update::testkit::{TarEntry, TestKey, tar_gz};
use gammity_update::{
    Comparison, GitHub, UpdateError, compare, download_verified, install, parse_version,
};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};

const ARCH: &str = "x86_64";
const REPO: &str = "test-owner/gammity";

/// What the fake server serves.
#[derive(Debug, Clone, Default)]
struct Fake {
    releases: Vec<Value>,
    files: HashMap<String, Vec<u8>>,
}

async fn latest(State(fake): State<Arc<Fake>>) -> Response {
    fake.releases
        .iter()
        .filter(|r| !r["prerelease"].as_bool().unwrap_or(false))
        .max_by_key(|r| parse_version(r["tag_name"].as_str().unwrap()).unwrap())
        .map_or_else(
            || StatusCode::NOT_FOUND.into_response(),
            |r| axum::Json(r.clone()).into_response(),
        )
}

async fn list(State(fake): State<Arc<Fake>>) -> Response {
    axum::Json(fake.releases.clone()).into_response()
}

async fn by_tag(State(fake): State<Arc<Fake>>, Path(tag): Path<String>) -> Response {
    fake.releases
        .iter()
        .find(|r| r["tag_name"] == tag.as_str())
        .map_or_else(
            || StatusCode::NOT_FOUND.into_response(),
            |r| axum::Json(r.clone()).into_response(),
        )
}

async fn file(State(fake): State<Arc<Fake>>, Path(name): Path<String>) -> Response {
    fake.files.get(&name).map_or_else(
        || StatusCode::NOT_FOUND.into_response(),
        |b| b.clone().into_response(),
    )
}

fn fake_binary(version: &str) -> Vec<u8> {
    format!("#!/bin/sh\n[ \"$1\" = version ] && echo \"gammity {version}\"\n").into_bytes()
}

fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|b| format!("{b:02x}")).collect()
}

/// How a test release is broken.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Tamper {
    None,
    /// The served tarball differs from the one in `SHA256SUMS`.
    Tarball,
    /// `SHA256SUMS` was changed after signing.
    Sums,
    /// Signed with another key.
    WrongKey,
    /// The trusted comment names another release.
    OtherTag,
}

/// Builds a release `tag` whose files are served under `{base}/dl/`; the URLs are filled in
/// once the server address is known (`BASE` placeholder).
fn release(fake: &mut Fake, tag: &str, key: &TestKey, tamper: Tamper, prerelease: bool) {
    let version = parse_version(tag).unwrap();
    let dir = format!("gammity-{version}-{ARCH}-linux-musl");
    let binary = fake_binary(&version.to_string());
    let bin_path = format!("{dir}/gammity");
    let tarball = tar_gz(&[
        TarEntry::file(&format!("{dir}/README.md"), b"readme", 0o644),
        TarEntry::file(&bin_path, &binary, 0o755),
    ]);
    let tar_name = format!("{dir}.tar.gz");
    let mut sums = format!(
        "{}  {tar_name}\n{}  gammity-{ARCH}-linux-musl\n",
        hex(&Sha256::digest(&tarball)),
        hex(&Sha256::digest(&binary))
    );
    let comment = if tamper == Tamper::OtherTag {
        "gammity v0.0.1 SHA256SUMS".to_owned()
    } else {
        format!("gammity {tag} SHA256SUMS")
    };
    let sig = if tamper == Tamper::WrongKey {
        TestKey::with_seed([42; 32]).sign(sums.as_bytes(), &comment)
    } else {
        key.sign(sums.as_bytes(), &comment)
    };
    if tamper == Tamper::Sums {
        // Point the checksum at a different tarball after signing.
        sums = sums.replacen(&hex(&Sha256::digest(&tarball))[..8], "00000000", 1);
    }
    let served_tarball = if tamper == Tamper::Tarball {
        let mut t = tarball;
        let last = t.len() - 1;
        t[last] ^= 0xff;
        t
    } else {
        tarball
    };
    let prefix = format!("{tag}-");
    let asset = |name: &str, size: usize| {
        json!({
            "name": name,
            "browser_download_url": format!("BASE/dl/{prefix}{name}"),
            "size": size,
        })
    };
    fake.releases.push(json!({
        "tag_name": tag,
        "html_url": format!("https://github.com/{REPO}/releases/tag/{tag}"),
        "prerelease": prerelease,
        "draft": false,
        "assets": [
            asset(&tar_name, served_tarball.len()),
            asset("SHA256SUMS", sums.len()),
            asset("SHA256SUMS.minisig", sig.len()),
        ],
    }));
    fake.files
        .insert(format!("{prefix}{tar_name}"), served_tarball);
    fake.files
        .insert(format!("{prefix}SHA256SUMS"), sums.into_bytes());
    fake.files
        .insert(format!("{prefix}SHA256SUMS.minisig"), sig.into_bytes());
}

/// Resolves the `BASE` placeholder against the server address and starts serving.
async fn start(mut fake: Fake) -> GitHub {
    let base = serve_resolved(&mut fake).await;
    GitHub::new(&base, REPO, None).unwrap()
}

async fn serve_resolved(fake: &mut Fake) -> String {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let base = format!("http://{}", listener.local_addr().unwrap());
    let text = serde_json::to_string(&fake.releases)
        .unwrap()
        .replace("BASE", &base);
    fake.releases = serde_json::from_str(&text).unwrap();
    let app = Router::new()
        .route("/repos/test-owner/gammity/releases/latest", get(latest))
        .route("/repos/test-owner/gammity/releases", get(list))
        .route("/repos/test-owner/gammity/releases/tags/{tag}", get(by_tag))
        .route("/dl/{name}", get(file))
        .with_state(Arc::new(fake.clone()));
    tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
    base
}

struct TempDir(PathBuf);

impl TempDir {
    fn new(tag: &str) -> Self {
        let dir = std::env::temp_dir().join(format!(
            "gammity-fake-github-{tag}-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        fs::create_dir_all(&dir).unwrap();
        Self(dir)
    }

    /// A fake installed `gammity 0.1.0`.
    fn installed(&self) -> PathBuf {
        let exe = self.0.join("gammity");
        fs::write(&exe, fake_binary("0.1.0")).unwrap();
        fs::set_permissions(&exe, fs::Permissions::from_mode(0o755)).unwrap();
        exe
    }
}

impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

fn running() -> semver::Version {
    parse_version("0.1.0").unwrap()
}

#[tokio::test]
async fn check_latest_and_prerelease() {
    let key = TestKey::new();
    let mut fake = Fake::default();
    release(&mut fake, "v0.1.0", &key, Tamper::None, false);
    release(&mut fake, "v0.2.0", &key, Tamper::None, false);
    release(&mut fake, "v0.3.0-rc.1", &key, Tamper::None, true);
    let gh = start(fake).await;

    let latest = gh.latest(false).await.unwrap();
    assert_eq!(latest.tag_name, "v0.2.0");
    assert_eq!(
        compare(&running(), &parse_version(&latest.tag_name).unwrap()),
        Comparison::Newer
    );
    let pre = gh.latest(true).await.unwrap();
    assert_eq!(pre.tag_name, "v0.3.0-rc.1");
    let same = gh.by_tag("v0.1.0").await.unwrap();
    assert_eq!(
        compare(&running(), &parse_version(&same.tag_name).unwrap()),
        Comparison::Same
    );
    assert!(matches!(
        gh.by_tag("v9.9.9").await,
        Err(UpdateError::NotFound(_))
    ));
}

#[tokio::test]
async fn update_installs_verified_binary() {
    let key = TestKey::new();
    let mut fake = Fake::default();
    release(&mut fake, "v0.2.0", &key, Tamper::None, false);
    let gh = start(fake).await;
    let tmp = TempDir::new("ok");
    let exe = tmp.installed();

    let release = gh.latest(false).await.unwrap();
    let verified = download_verified(&gh, &release, ARCH, &key.public_key())
        .await
        .unwrap();
    assert_eq!(verified.version.to_string(), "0.2.0");
    let done = install::install(&exe, &verified.bytes, &verified.version).unwrap();
    assert_eq!(done.reported, "gammity 0.2.0");
    assert_eq!(install::smoke_test(&exe, None).unwrap(), "gammity 0.2.0");
    assert_eq!(install::rollback(&exe).unwrap(), "gammity 0.1.0");
    assert_eq!(install::smoke_test(&exe, None).unwrap(), "gammity 0.1.0");
}

/// Runs the download for a broken release and checks that it is refused and nothing changed.
async fn refused(tamper: Tamper) -> UpdateError {
    let key = TestKey::new();
    let mut fake = Fake::default();
    release(&mut fake, "v0.2.0", &key, tamper, false);
    let gh = start(fake).await;
    let tmp = TempDir::new("tamper");
    let exe = tmp.installed();
    let release = gh.by_tag("v0.2.0").await.unwrap();
    let err = download_verified(&gh, &release, ARCH, &key.public_key())
        .await
        .expect_err("a tampered release must be refused");
    assert_eq!(install::smoke_test(&exe, None).unwrap(), "gammity 0.1.0");
    assert!(!install::backup_path(&exe).exists());
    err
}

#[tokio::test]
async fn tampered_tarball_refused() {
    let err = refused(Tamper::Tarball).await;
    assert!(
        matches!(&err, UpdateError::Verification(m) if m.contains("checksum mismatch")),
        "{err}"
    );
}

#[tokio::test]
async fn tampered_sums_refused() {
    let err = refused(Tamper::Sums).await;
    assert!(
        matches!(&err, UpdateError::Verification(m) if m.contains("does not verify")),
        "{err}"
    );
}

#[tokio::test]
async fn wrong_key_refused() {
    let err = refused(Tamper::WrongKey).await;
    assert!(matches!(&err, UpdateError::Verification(_)), "{err}");
}

#[tokio::test]
async fn other_tag_in_trusted_comment_refused() {
    let err = refused(Tamper::OtherTag).await;
    assert!(
        matches!(&err, UpdateError::Verification(m) if m.contains("does not name the release")),
        "{err}"
    );
}

#[tokio::test]
async fn embedded_release_key_refuses_test_signatures() {
    let key = TestKey::new();
    let mut fake = Fake::default();
    release(&mut fake, "v0.2.0", &key, Tamper::None, false);
    let gh = start(fake).await;
    let release = gh.latest(false).await.unwrap();
    let err = download_verified(&gh, &release, ARCH, gammity_update::RELEASE_PUBLIC_KEY)
        .await
        .expect_err("refused");
    assert!(matches!(err, UpdateError::Verification(_)), "{err}");
}

#[tokio::test]
async fn missing_arch_refused() {
    let key = TestKey::new();
    let mut fake = Fake::default();
    release(&mut fake, "v0.2.0", &key, Tamper::None, false);
    let gh = start(fake).await;
    let release = gh.latest(false).await.unwrap();
    let err = download_verified(&gh, &release, "aarch64", &key.public_key())
        .await
        .expect_err("refused");
    assert!(matches!(err, UpdateError::NotFound(_)), "{err}");
}
