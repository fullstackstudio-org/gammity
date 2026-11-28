//! Helpers shared by the integration tests of `gammity-epg`.

#![allow(
    dead_code,
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::needless_pass_by_value
)]

use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU32, Ordering};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use gammity_config::Config;
use gammity_epg::{EpgStore, SourceStatus};

/// A scratch directory that is removed on drop.
pub struct TempDir(PathBuf);

impl TempDir {
    pub fn new(name: &str) -> Self {
        static N: AtomicU32 = AtomicU32::new(0);
        let dir = std::env::temp_dir().join(format!(
            "gammity-epg-test-{}-{}-{name}",
            std::process::id(),
            N.fetch_add(1, Ordering::Relaxed)
        ));
        std::fs::create_dir_all(&dir).unwrap();
        Self(dir)
    }

    pub fn path(&self) -> &Path {
        &self.0
    }

    pub fn file(&self, name: &str) -> PathBuf {
        self.0.join(name)
    }
}

impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

pub fn now() -> i64 {
    i64::try_from(
        SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_secs(),
    )
    .unwrap()
}

/// `20260131203000 +0000` for a Unix time.
pub fn xmltv_time(unix: i64) -> String {
    jiff::Timestamp::from_second(unix)
        .unwrap()
        .strftime("%Y%m%d%H%M%S +0000")
        .to_string()
}

/// A small guide: channels `a` and `b`; programmes on both, relative to the real clock.
/// `a` has "News" (started 1 h ago, ends in 1 h) and "Film" (next, 2 h); `b` has "Other".
pub fn small_guide() -> String {
    let n = now();
    let t = xmltv_time;
    format!(
        r#"<?xml version="1.0" encoding="UTF-8"?>
<tv>
  <channel id="a"><display-name lang="en">Channel A</display-name></channel>
  <channel id="b"><display-name>Channel B</display-name><icon src="http://img.example/b.png"/></channel>
  <programme start="{}" stop="{}" channel="a"><title lang="en">News</title><desc>Headlines</desc></programme>
  <programme start="{}" stop="{}" channel="a"><title lang="en">Film</title></programme>
  <programme start="{}" stop="{}" channel="b"><title>Other</title></programme>
</tv>"#,
        t(n - 3600),
        t(n + 3600),
        t(n + 3600),
        t(n + 3600 * 3),
        t(n - 3600),
        t(n + 3600),
    )
}

/// A config from JSON.
pub fn config_json(json: &serde_json::Value) -> Config {
    gammity_config::parse_value(json).expect("valid config")
}

/// A config with the given sources (JSON) and one stream that uses `source`/`channel`.
pub fn config(sources: serde_json::Value, stream_epg: Option<(&str, &str)>) -> Config {
    let mut json = serde_json::json!({
        "version": 1,
        "epg": { "sources": sources },
    });
    if let Some((source, channel)) = stream_epg {
        json["streams"] = serde_json::json!([{
            "id": "s1",
            "inputs": [{ "id": "i", "type": "udp", "address": "239.255.0.1" }],
            "epg": { "source": source, "channel": channel }
        }]);
    }
    gammity_config::parse_value(&json).expect("valid config")
}

/// Polls until `pred` holds for the status of `source`; panics after 15 seconds.
pub async fn wait_for(
    store: &EpgStore,
    source: &str,
    what: &str,
    pred: impl Fn(&SourceStatus) -> bool,
) -> SourceStatus {
    let deadline = tokio::time::Instant::now() + Duration::from_secs(15);
    loop {
        if let Some(status) = store.source(source)
            && pred(&status)
        {
            return status;
        }
        assert!(
            tokio::time::Instant::now() < deadline,
            "timed out waiting for {what}; status: {:?}",
            store.source(source)
        );
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
}
