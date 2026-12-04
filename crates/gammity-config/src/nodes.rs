//! Nodes: the authored form (`nodes[]`) and how it reaches the runtime lists.
//!
//! `nodes[]` is the authored form of every other gammity server; the machinery (link
//! guards, link state, election, scheduler, balancer, the server switcher) reads the runtime
//! lists `link.upstreams`, `link.peers`, `link.mirrors`, `cluster.nodes` and `ui.servers`.
//! [`Config::resolve`] moves every node entry into the list of its relation, marked with a
//! [`NodeMark`](crate::model::NodeMark); marked entries are not serialised from the lists, so
//! the canonical JSON of a config is the document as written and a typed change reaches the
//! document at the authored path. See [`resolve`] for the rules.

pub mod components;
mod convert;
pub mod entry;
pub mod policy;
mod resolve;

pub use convert::{Moved, Note, convert_counted, convert_document, resolves_equal};
pub use entry::{NodeEntry, Spelling, edit, insert, neighbor_spelling, written_at};
pub use resolve::resolve;

use crate::model::{Config, Link, Node, UiConfig};

/// `nodes` as [`Config::resolve`] last resolved it, and which of them reached a runtime list.
/// It tells a typed change made on a runtime list (written back into `nodes[]`) apart from one
/// made on `nodes[]` itself. Not part of the config's value: it compares equal to every
/// other baseline.
#[derive(Debug, Clone, Default)]
pub struct Baseline {
    pub(crate) nodes: Vec<Node>,
    /// Per entry of `nodes`: whether it reached its runtime list (a neighbor needs a
    /// `cluster` section).
    pub(crate) placed: Vec<bool>,
}

impl PartialEq for Baseline {
    fn eq(&self, _: &Self) -> bool {
        true
    }
}

impl Config {
    /// Resolves `nodes[]` (and the `take` and `manage` of entries in the older spelling) into
    /// the runtime lists. Idempotent. A typed change made since the last resolve on an entry
    /// that came from `nodes[]` (a rotated key, a removed peer) is written back into its node
    /// first, unless the node itself was changed as well (then the node wins). Called when a
    /// config is parsed and by the store after every typed change.
    pub fn resolve(&mut self) {
        resolve(self);
    }

    /// This config, resolved.
    #[must_use]
    pub fn resolved(mut self) -> Self {
        self.resolve();
        self
    }

    /// Whether resolving would change nothing: every entry made from `nodes[]`, `take` or
    /// `manage` is in place and up to date.
    #[must_use]
    pub fn is_resolved(&self) -> bool {
        let mut again = self.clone();
        again.resolve();
        resolve::same_lists(self, &again) && self.nodes == again.nodes
    }

    /// Adds `node` to `nodes[]` and resolves it into its runtime list: a typed change that
    /// writes the new spelling.
    pub fn add_node(&mut self, node: Node) {
        self.resolve();
        self.nodes.push(node);
        self.resolve();
    }
}

/// Whether `link` serialises to nothing: no entry written in its lists and every other key at
/// its default. Entries made by [`Config::resolve`] do not count.
#[must_use]
pub(crate) fn link_unwritten(link: &Link) -> bool {
    let made = link.peers.iter().any(|e| e.node.is_made())
        || link.upstreams.iter().any(|e| e.node.is_made())
        || link.mirrors.iter().any(|e| e.node.is_made());
    if !made {
        return *link == Link::default();
    }
    let mut written = link.clone();
    written.peers.retain(|e| !e.node.is_made());
    written.upstreams.retain(|e| !e.node.is_made());
    written.mirrors.retain(|e| !e.node.is_made());
    written == Link::default()
}

/// Whether `ui` serialises to nothing (entries of `ui.servers` made by [`Config::resolve`] do
/// not count).
#[must_use]
pub(crate) fn ui_unwritten(ui: &UiConfig) -> bool {
    if !ui.servers.iter().any(|e| e.node.is_made()) {
        return *ui == UiConfig::default();
    }
    let mut written = ui.clone();
    written.servers.retain(|e| !e.node.is_made());
    written == UiConfig::default()
}
