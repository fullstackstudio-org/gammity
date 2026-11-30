//! TEST ONLY: writes a release signed with the fixed-seed test key as static files, so a plain
//! HTTP file server on loopback can stand in for GitHub in end-to-end tests of
//! `gammity update` and of updates from the API (a binary built with the `test-release-key`
//! feature trusts that key; release builds never do).
//!
//! ```text
//! cargo run -p gammity-update --features test-util --example fake_release -- \
//!     <out-dir> <base-url> <tag> <binary> [--arch x86_64] [--latest] [--prerelease]
//! ```
//!
//! Layout under `<out-dir>` (serve it at `<base-url>` and point `GAMMITY_UPDATE_API_URL` at
//! `<base-url>`, `GAMMITY_UPDATE_REPO` at `o/n`):
//!
//! - `repos/o/n/releases/tags/<tag>` and, with `--latest`, `repos/o/n/releases/latest`;
//! - `dl/<tag>/gammity-<version>-<arch>-linux-musl.tar.gz`, `SHA256SUMS`, `SHA256SUMS.minisig`.

use std::fmt::Write as _;
use std::path::PathBuf;

use gammity_update::testkit::{TarEntry, TestKey, tar_gz};
use sha2::{Digest, Sha256};

fn hex(bytes: &[u8]) -> String {
    bytes.iter().fold(String::new(), |mut s, b| {
        let _ = write!(s, "{b:02x}");
        s
    })
}

fn main() -> Result<(), Box<dyn std::error::Error>> {
    let mut positional = Vec::new();
    let mut arch = "x86_64".to_owned();
    let mut latest = false;
    let mut prerelease = false;
    let mut args = std::env::args().skip(1);
    while let Some(arg) = args.next() {
        match arg.as_str() {
            "--arch" => arch = args.next().ok_or("--arch needs a value")?,
            "--latest" => latest = true,
            "--prerelease" => prerelease = true,
            _ => positional.push(arg),
        }
    }
    let [out, base, tag, binary] = <[String; 4]>::try_from(positional).map_err(|_| {
        "usage: fake_release <out-dir> <base-url> <tag> <binary> [--arch A] [--latest] [--prerelease]"
    })?;
    let out = PathBuf::from(out);
    let base = base.trim_end_matches('/').to_owned();
    let version = gammity_update::parse_version(&tag)?;
    let binary = std::fs::read(&binary)?;

    let dir = format!("gammity-{version}-{arch}-linux-musl");
    let tarball = tar_gz(&[
        TarEntry::file(&format!("{dir}/README.md"), b"TEST ONLY release\n", 0o644),
        TarEntry::file(&format!("{dir}/gammity"), &binary, 0o755),
    ]);
    let tar_name = format!("{dir}.tar.gz");
    let sums = format!("{}  {tar_name}\n", hex(&Sha256::digest(&tarball)));
    let sig = TestKey::new().sign(sums.as_bytes(), &format!("gammity {tag} SHA256SUMS"));

    let dl = out.join("dl").join(&tag);
    std::fs::create_dir_all(&dl)?;
    std::fs::write(dl.join(&tar_name), &tarball)?;
    std::fs::write(dl.join("SHA256SUMS"), sums.as_bytes())?;
    std::fs::write(dl.join("SHA256SUMS.minisig"), sig.as_bytes())?;

    let asset = |name: &str, size: usize| {
        serde_json::json!({
            "name": name,
            "browser_download_url": format!("{base}/dl/{tag}/{name}"),
            "size": size,
        })
    };
    let release = serde_json::json!({
        "tag_name": tag,
        "html_url": format!("{base}/release/{tag}"),
        "prerelease": prerelease,
        "draft": false,
        "assets": [
            asset(&tar_name, tarball.len()),
            asset("SHA256SUMS", sums.len()),
            asset("SHA256SUMS.minisig", sig.len()),
        ],
    });
    let api = out.join("repos/o/n/releases");
    std::fs::create_dir_all(api.join("tags"))?;
    let text = serde_json::to_string_pretty(&release)?;
    std::fs::write(api.join("tags").join(&tag), &text)?;
    if latest {
        std::fs::write(api.join("latest"), &text)?;
    }
    println!("wrote TEST ONLY release {tag} under {}", out.display());
    Ok(())
}
