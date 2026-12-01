//! The link keys of a cluster (task 15.4, AD-72 point 2): inside a cluster every node is a
//! link peer and a link upstream of every other node, with no `link.peers` or
//! `link.upstreams` entry.
//!
//! - The key is derived from the cluster secret: `HKDF(cluster.secret, info "link")`, and
//!   the signing keys of the [`LINK`] domain are derived from that, so a link signature of a
//!   node is never a cluster signature (and the other way round), and a server outside the
//!   cluster cannot make one: it lacks the secret.
//! - During a rotation the keys of both secrets are accepted (`previous_secret` and
//!   `next_secret`, the same rule as the cluster's own keys); requests are signed with the
//!   current one.
//! - [`NodeRing`] answers for the other nodes of the running cluster section only: the id of
//!   a `link.peers` entry finds nothing here, and this node's own id neither.
//!
//! Which listener accepts which sender is decided in [`crate::link::guard`]: a node id only
//! on a listener with the `cluster` role, a `link.peers` id only on a listener with the
//! `link` role.

use std::sync::Arc;

use gammity_config::ConfigStore;
use gammity_config::model::Cluster;

use crate::peer::auth::{CLUSTER, KeyRing, LINK, Secrets, SigningKeys};

/// The purpose label of the link secret under the cluster secret.
const PURPOSE: &str = "link";

/// The link secret of one cluster secret.
fn link_secret(secret: &[u8]) -> zeroize::Zeroizing<[u8; 32]> {
    crate::peer::auth::derive(CLUSTER, secret, PURPOSE)
}

/// The link signing keys of the cluster secrets in `secrets` (current, previous, next).
#[must_use]
pub fn derive(secrets: Secrets<'_>) -> SigningKeys {
    let current = link_secret(secrets.current);
    let previous = secrets.previous.map(link_secret);
    let next = secrets.next.map(link_secret);
    SigningKeys::derive(
        LINK,
        Secrets {
            current: &current[..],
            previous: previous.as_ref().map(|p| &p[..]),
            next: next.as_ref().map(|n| &n[..]),
        },
    )
}

/// The [`KeyRing`] of `/link/v1/` on cluster listeners: one key set for every other node of
/// the running cluster section.
#[derive(Debug)]
pub struct NodeRing {
    keys: Arc<arc_swap::ArcSwap<SigningKeys>>,
    store: ConfigStore,
    boot: Cluster,
}

impl NodeRing {
    /// The ring of the cluster `boot` (the section this node started with), following the
    /// node list of the running config in `store`. `keys` is swapped by a secret rotation
    /// (task 18.6).
    #[must_use]
    pub fn new(
        keys: Arc<arc_swap::ArcSwap<SigningKeys>>,
        store: ConfigStore,
        boot: Cluster,
    ) -> Self {
        Self { keys, store, boot }
    }

    /// Whether `sender` is another node of the running cluster section.
    #[must_use]
    pub fn is_node(&self, sender: &str) -> bool {
        let config = self.store.config();
        let cluster = match &config.cluster {
            Some(c) if c.id == self.boot.id => c,
            _ => &self.boot,
        };
        is_other_node(cluster, sender)
    }
}

/// Whether `sender` is a node of `cluster` other than the node itself.
#[must_use]
pub fn is_other_node(cluster: &Cluster, sender: &str) -> bool {
    sender != cluster.id && cluster.node(sender).is_some()
}

impl KeyRing for NodeRing {
    fn keys(&self, sender: &str) -> Option<Arc<SigningKeys>> {
        self.is_node(sender).then(|| self.keys.load_full())
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use super::*;
    use crate::peer::auth::{RequestFacts, Verifier, body_hash};

    const SECRET: &[u8] = b"cluster-secret-0123456789abcdef-0123";
    const OTHER: &[u8] = b"another-cluster-secret-0123456789abc";

    struct Fixed(Arc<SigningKeys>);
    impl KeyRing for Fixed {
        fn keys(&self, _sender: &str) -> Option<Arc<SigningKeys>> {
            Some(Arc::clone(&self.0))
        }
    }

    fn one(secret: &[u8]) -> Secrets<'_> {
        Secrets {
            current: secret,
            previous: None,
            next: None,
        }
    }

    /// Whether a request signed by `signer` as node `b` verifies at node `a` with `ring`.
    fn verifies(signer: &SigningKeys, ring: Arc<SigningKeys>) -> bool {
        let verifier = Verifier::new(signer.domain(), "a");
        let hash = body_hash(b"");
        let facts = RequestFacts {
            method: "GET",
            path_and_query: "/link/v1/hello",
            body_hash: &hash,
            audience: "a",
            range: "",
            if_none_match: "",
        };
        let now = crate::peer::auth::now_ms();
        let headers = signer.sign_request("b", &facts, now, "00112233445566778899aabbccddeeff");
        verifier
            .verify(
                &crate::peer::auth::HeaderFacts {
                    node: Some(&headers.node),
                    timestamp: Some(&headers.timestamp),
                    nonce: Some(&headers.nonce),
                    signature: Some(&headers.signature),
                },
                &facts,
                now,
                &Fixed(ring),
            )
            .is_ok()
    }

    #[test]
    fn nodes_of_one_cluster_verify_each_other() {
        let a = Arc::new(derive(one(SECRET)));
        let b = derive(one(SECRET));
        assert!(verifies(&b, a));
    }

    #[test]
    fn a_server_without_the_secret_cannot_sign_for_the_cluster() {
        let ring = Arc::new(derive(one(SECRET)));
        let outsider = derive(one(OTHER));
        assert!(!verifies(&outsider, Arc::clone(&ring)));
        // Signing with the cluster secret itself (instead of the derived link secret) does
        // not work either: the link key is a key of its own.
        let raw = SigningKeys::single(LINK, SECRET);
        assert!(!verifies(&raw, ring));
    }

    #[test]
    fn the_link_keys_are_not_the_cluster_keys() {
        let link = derive(one(SECRET));
        let cluster = SigningKeys::single(CLUSTER, SECRET);
        assert_eq!(link.domain(), LINK);
        // A cluster signature is not a link signature, whatever the ring says.
        assert!(!verifies(&cluster, Arc::new(derive(one(SECRET)))));
        let link_ring = Arc::new(SigningKeys::single(CLUSTER, &link_secret(SECRET)[..]));
        assert!(!verifies(&link, link_ring));
    }

    #[test]
    fn a_rotation_accepts_both_secrets() {
        // Node a has rotated (new secret current, old one previous); node b has not yet.
        let rotated = Arc::new(derive(Secrets {
            current: OTHER,
            previous: Some(SECRET),
            next: None,
        }));
        let old = derive(one(SECRET));
        assert!(verifies(&old, Arc::clone(&rotated)), "old secret accepted");
        let new = derive(one(OTHER));
        assert!(verifies(&new, Arc::clone(&rotated)), "new secret accepted");
        // Announced next secret: a node that already signs with it is accepted too.
        let announcing = Arc::new(derive(Secrets {
            current: SECRET,
            previous: None,
            next: Some(OTHER),
        }));
        assert!(verifies(&new, announcing));
        // After the rotation, the old secret is gone.
        let done = Arc::new(derive(one(OTHER)));
        assert!(!verifies(&old, done));
    }

    #[test]
    fn the_ring_answers_for_other_nodes_only() {
        let cluster: Cluster = serde_json::from_value(serde_json::json!({
            "id": "a", "secret": "cluster-secret-0123456789abcdef-0123",
            "allow_plaintext": true,
            "nodes": [
                { "id": "a", "url": "http://127.0.0.1:1" },
                { "id": "b", "url": "http://127.0.0.1:2" }
            ]
        }))
        .unwrap();
        assert!(is_other_node(&cluster, "b"));
        assert!(!is_other_node(&cluster, "a"), "not this node");
        assert!(!is_other_node(&cluster, "edge"), "not a link peer");
    }
}
