//! A fixture `/proc`, `/sys` and `/dev` tree for the tests of the checks.

use std::{
    path::PathBuf,
    sync::atomic::{AtomicU32, Ordering},
};

use gammity_config::model::NetSettings;

use super::{Check, Context, ServerFacts};
use crate::doctor::net::Host;

/// A fixture tree in a temporary directory, removed on drop.
pub(super) struct Tree(pub(super) PathBuf);

impl Tree {
    pub(super) fn new(files: &[(&str, &str)]) -> Self {
        static N: AtomicU32 = AtomicU32::new(0);
        let dir = std::env::temp_dir().join(format!(
            "gammity-optimize-{}-{}",
            std::process::id(),
            N.fetch_add(1, Ordering::Relaxed)
        ));
        std::fs::create_dir_all(&dir).unwrap();
        let tree = Self(dir);
        for (rel, content) in files {
            tree.write(rel, content);
        }
        tree
    }

    pub(super) fn write(&self, rel: &str, content: &str) {
        let path = self.0.join(rel);
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(path, content).unwrap();
    }

    pub(super) fn link(&self, rel: &str, target: &str) {
        let path = self.0.join(rel);
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        #[cfg(unix)]
        std::os::unix::fs::symlink(target, path).unwrap();
    }

    pub(super) fn host(&self) -> Host {
        Host {
            root: self.0.clone(),
            linux: true,
            qdiscs: Ok(Vec::new()),
            wanted: NetSettings::default(),
        }
    }

    /// A context on this tree with no disk, no ethtool and no server facts.
    pub(super) fn context(&self) -> Context {
        Context {
            host: self.host(),
            server: ServerFacts::default(),
            disk: |_| Err("no disk in the test".to_owned()),
            ethtool_rings: |_| Err("ethtool is not installed".to_owned()),
            previous_udp: None,
            now_ms: 1_000_000,
        }
    }
}

impl Drop for Tree {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

pub(super) fn find<'a>(checks: &'a [Check], id: &str) -> &'a Check {
    checks.iter().find(|c| c.id == id).unwrap_or_else(|| {
        panic!(
            "no check {id}: {:?}",
            checks.iter().map(|c| &c.id).collect::<Vec<_>>()
        )
    })
}
