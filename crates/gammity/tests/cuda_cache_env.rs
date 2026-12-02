//! `gammity run` gives the ffmpeg processes it starts a CUDA kernel cache below the data
//! directory (`CUDA_CACHE_PATH`): a systemd service without `User=` has no `HOME`, so the
//! driver's default cache (`$HOME/.nv/ComputeCache`) is missing there and every CUDA filter
//! instance compiles its kernels again at each worker start (more than 30 s for a
//! three-rendition ladder on a GTX 1080 Ti). A fake ffmpeg records the environment it gets;
//! no GPU needed.

#![allow(clippy::unwrap_used, clippy::expect_used)]

mod support;

use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::time::Duration;

use serde_json::json;
use support::link::{LinkNode, LinkRig, Ports, wait_until};

/// A fake ffmpeg that appends its `CUDA_CACHE_PATH` (or `unset`) to `env` next to it.
fn fake_ffmpeg(dir: &Path) -> PathBuf {
    let path = dir.join("ffmpeg");
    std::fs::write(
        &path,
        r#"#!/bin/sh
echo "${CUDA_CACHE_PATH:-unset}" >> "$(dirname "$0")/env"
case "$*" in
  *-version*) echo "ffmpeg version 7.7.7 test";;
  *-encoders*) printf ' V..... = Video\n ------\n V....D libx264 libx264 H.264\n A....D aac AAC\n';;
  *-decoders*) printf ' ------\n V....D h264 H.264\n';;
  *-filters*) printf ' ------\n ... scale V->V Scale\n';;
  *-hwaccels*) printf 'Hardware acceleration methods:\n';;
esac
exit 0
"#,
    )
    .unwrap();
    std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o755)).unwrap();
    path
}

/// Starts a node whose ffmpeg is the fake one, asks for the capabilities (the probe runs
/// ffmpeg) and returns what the fake ffmpeg saw.
fn seen_by_ffmpeg(tag: &str, env: &[(&str, &str)]) -> (String, PathBuf) {
    let rig = LinkRig::new(tag);
    let ffmpeg = fake_ffmpeg(rig.root());
    let n = LinkNode::start_full(
        rig.root(),
        "n",
        Ports::new(),
        json!({}),
        json!([]),
        &json!(["api"]),
        &json!({ "settings": { "ffmpeg_path": ffmpeg.display().to_string() } }),
        env,
    );
    let _ = n.data("/api/v1/transcoding/capabilities");
    let seen = rig.root().join("env");
    wait_until("the probe ran ffmpeg", Duration::from_secs(30), || {
        std::fs::read_to_string(&seen).is_ok_and(|s| !s.is_empty())
    });
    let first = std::fs::read_to_string(&seen)
        .unwrap()
        .lines()
        .next()
        .unwrap()
        .to_owned();
    (first, n.data_dir())
}

#[test]
fn ffmpeg_gets_a_cuda_kernel_cache_below_the_data_directory() {
    if std::env::var_os("CUDA_CACHE_PATH").is_some() {
        // The process environment sets one; it wins, so there is nothing to see here.
        eprintln!("skipped: CUDA_CACHE_PATH is set in the environment of the test");
        return;
    }
    let (seen, data_dir) = seen_by_ffmpeg("cuda-cache-default", &[]);
    assert_eq!(PathBuf::from(&seen), data_dir.join("cache").join("cuda"));
}

#[test]
fn an_explicit_cuda_cache_path_wins() {
    let (seen, _) = seen_by_ffmpeg(
        "cuda-cache-explicit",
        &[("CUDA_CACHE_PATH", "/var/cache/somewhere-else")],
    );
    assert_eq!(seen, "/var/cache/somewhere-else");
}
