//! Validation of the gammity link (`link`, `link` outputs, the `link` listener role; AD-72):
//! peer ids and keys, the grants, the outputs that offer a stream and the listeners that
//! serve `/link/v1/`.

use std::collections::{HashMap, HashSet};

use super::{ID_RULE, Validator, valid_id};
use crate::model::{
    Config, LinkOutput, LinkShare, LinkStreams, ListenerRole, MAX_LINK_PEERS, MIN_LINK_KEY_LEN,
    Output,
};
use crate::secret::Secret;

impl Validator {
    pub(super) fn link(&mut self, c: &Config) {
        let link = &c.link;
        let has_listener = c
            .http
            .listeners
            .iter()
            .any(|l| l.roles.contains(&ListenerRole::Link));
        if let Some(id) = &link.id
            && !valid_id(id)
        {
            self.error("link.id", ID_RULE);
        }
        if link.publishes() && !has_listener {
            self.warn(
                "link.peers",
                "no listener has the link role: the peers cannot reach /link/v1/ (add \"link\" to the roles of a listener)",
            );
        }
        if !link.publishes() && has_listener && c.cluster.is_none() {
            self.warn(
                "http.listeners",
                "a listener has the link role but link.peers is empty: it serves nothing on /link/v1/",
            );
        }
        if link.srt_port == Some(0) {
            self.error("link.srt_port", "must be a port from 1 to 65535");
        }
        if link.peers.len() > MAX_LINK_PEERS {
            self.error(
                "link.peers",
                format!("at most {MAX_LINK_PEERS} peers (got {})", link.peers.len()),
            );
        }
        let categories: HashSet<&str> = c
            .streams
            .iter()
            .filter_map(|s| s.category.as_deref())
            .collect();
        let mut seen: HashMap<&str, usize> = HashMap::new();
        for (i, peer) in link.peers.iter().enumerate() {
            let base = format!("link.peers[{i}]");
            if !valid_id(&peer.id) {
                self.error(&format!("{base}.id"), ID_RULE);
            } else if let Some(first) = seen.insert(&peer.id, i) {
                self.error(
                    &format!("{base}.id"),
                    format!("peer id {:?} also appears in link.peers[{first}]", peer.id),
                );
            }
            self.link_key(&format!("{base}.key"), &peer.key);
            if let Some(previous) = &peer.previous_key {
                self.link_key(&format!("{base}.previous_key"), previous);
                if previous.raw() == peer.key.raw() {
                    self.warn(
                        &format!("{base}.previous_key"),
                        "is the same as key: remove it when the rotation is done",
                    );
                }
            }
            self.min(&format!("{base}.max_streams"), peer.max_streams, 1);
            self.link_share(&format!("{base}.share"), &peer.share);
            if let LinkStreams::Selector(sel) = &peer.streams {
                let path = format!("{base}.streams");
                if sel.ids.is_empty()
                    && sel.categories.is_empty()
                    && sel.tags.is_empty()
                    && sel.packages.is_empty()
                {
                    self.warn(&path, "the selector is empty: the peer sees no stream");
                }
                for (k, id) in sel.ids.iter().enumerate() {
                    if c.stream(id).is_none() {
                        self.warn(
                            &format!("{path}.ids[{k}]"),
                            format!("there is no stream {id:?}"),
                        );
                    }
                }
                for (k, cat) in sel.categories.iter().enumerate() {
                    if !categories.contains(cat.as_str()) {
                        self.warn(
                            &format!("{path}.categories[{k}]"),
                            format!("no stream has the category {cat:?}"),
                        );
                    }
                }
            }
        }
        self.link_outputs(c);
    }

    /// A link key: a valid reference, and a literal of at least [`MIN_LINK_KEY_LEN`]
    /// characters (an `${env:NAME}` is checked when it is resolved).
    fn link_key(&mut self, path: &str, key: &Secret) {
        self.secret(path, key);
        if let Some(text) = key.literal()
            && text.len() < MIN_LINK_KEY_LEN
        {
            self.error(
                path,
                format!("must be at least {MIN_LINK_KEY_LEN} characters (random)"),
            );
        }
    }

    fn link_share(&mut self, path: &str, share: &[LinkShare]) {
        let mut seen = HashSet::new();
        for (k, s) in share.iter().enumerate() {
            if !seen.insert(*s) {
                self.warn(
                    &format!("{path}[{k}]"),
                    format!("{:?} is listed twice", s.as_str()),
                );
            }
        }
    }

    /// One `link` output (the per-output checks; the cross-stream ones are in
    /// [`Self::link_outputs`]).
    pub(super) fn link_output(&mut self, base: &str, o: &LinkOutput) {
        self.range(
            &format!("{base}.srt_latency_ms"),
            o.srt_latency_ms.into(),
            20,
            10_000,
        );
        if let Some(share) = &o.share {
            self.link_share(&format!("{base}.share"), share);
        }
        if o.transports.is_empty() {
            self.error(
                &format!("{base}.transports"),
                "must name at least one transport",
            );
        }
    }

    /// At most one `link` output per stream, and its `peers` exist.
    fn link_outputs(&mut self, c: &Config) {
        let peers: Vec<&str> = c.link.peers.iter().map(|p| p.id.as_str()).collect();
        for (i, s) in c.streams.iter().enumerate() {
            let mut first: Option<usize> = None;
            for (k, o) in s.outputs.iter().enumerate() {
                let Output::Link(link) = o else { continue };
                let base = format!("streams[{i}].outputs[{k}]");
                if let Some(f) = first {
                    self.error(
                        &format!("{base}.type"),
                        format!(
                            "a stream has at most one link output (the first is streams[{i}].outputs[{f}])"
                        ),
                    );
                } else {
                    first = Some(k);
                }
                for (j, p) in link.peers.iter().enumerate() {
                    if !peers.contains(&p.as_str()) {
                        self.error(
                            &format!("{base}.peers[{j}]"),
                            super::unknown_reference(p, "a link peer", "link.peers", &peers),
                        );
                    }
                }
                if c.link.peers.is_empty() && link.enabled {
                    self.warn(
                        &base,
                        "link.peers is empty: nobody can read the stream over the link yet",
                    );
                }
            }
        }
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use crate::model::Config;
    use crate::validate::{Issue, validate};

    const KEY: &str = "0123456789abcdef0123456789abcdef";

    fn issues(json: &str) -> Vec<Issue> {
        let c: Config = serde_json::from_str(json).unwrap();
        validate(&c)
    }

    fn at<'a>(issues: &'a [Issue], path: &str) -> Vec<&'a Issue> {
        issues.iter().filter(|i| i.path == path).collect()
    }

    fn config(link: &str, streams: &str, listeners: &str) -> String {
        format!(
            r#"{{ "version": 1, "http": {{ "listeners": {listeners} }}, "link": {link}, "streams": {streams} }}"#
        )
    }

    const LISTENERS: &str =
        r#"[{ "bind": "127.0.0.1:8000" }, { "bind": "0.0.0.0:8443", "roles": ["link"] }]"#;
    const STREAM: &str = r#"[{ "id": "ch1", "category": "news", "inputs": [{ "type": "udp", "id": "in", "address": "239.255.0.1", "port": 5000 }],
        "outputs": [{ "type": "link", "id": "link" }] }]"#;

    #[test]
    fn a_good_link_section_is_clean() {
        let json = config(
            &format!(r#"{{ "id": "origin", "peers": [{{ "id": "edge", "key": "{KEY}" }}] }}"#),
            STREAM,
            LISTENERS,
        );
        let found = issues(&json);
        assert!(found.is_empty(), "{found:?}");
    }

    #[test]
    fn ids_must_be_unique_and_keys_long_enough() {
        let json = config(
            &format!(
                r#"{{ "peers": [{{ "id": "edge", "key": "{KEY}" }}, {{ "id": "edge", "key": "short" }},
                    {{ "id": "Bad Id", "key": "{KEY}", "previous_key": "{KEY}" }}] }}"#
            ),
            STREAM,
            LISTENERS,
        );
        let found = issues(&json);
        assert!(at(&found, "link.peers[1].id")[0].is_error(), "{found:?}");
        assert!(at(&found, "link.peers[1].key")[0].is_error(), "{found:?}");
        assert!(at(&found, "link.peers[2].id")[0].is_error(), "{found:?}");
        assert!(!at(&found, "link.peers[2].previous_key")[0].is_error());
        // An env reference is checked when resolved, not here.
        let json = config(
            r#"{ "peers": [{ "id": "edge", "key": "${env:GAMMITY_TEST_LINK_KEY_UNSET}" }] }"#,
            STREAM,
            LISTENERS,
        );
        let found = issues(&json);
        assert!(found.iter().all(|i| !i.is_error()), "{found:?}");
    }

    #[test]
    fn one_link_output_per_stream_and_known_peers() {
        let streams = r#"[{ "id": "ch1", "inputs": [{ "type": "udp", "id": "in", "address": "239.255.0.1", "port": 5000 }],
            "outputs": [{ "type": "link", "id": "a", "peers": ["edge", "ghost"] }, { "type": "link", "id": "b" }] }]"#;
        let json = config(
            &format!(r#"{{ "peers": [{{ "id": "edge", "key": "{KEY}" }}] }}"#),
            streams,
            LISTENERS,
        );
        let found = issues(&json);
        assert!(
            at(&found, "streams[0].outputs[1].type")[0].is_error(),
            "{found:?}"
        );
        assert!(
            at(&found, "streams[0].outputs[0].peers[1]")[0].is_error(),
            "{found:?}"
        );
        assert!(at(&found, "streams[0].outputs[0].peers[0]").is_empty());
    }

    #[test]
    fn the_link_role_is_not_a_default_role_and_its_absence_is_warned() {
        let json = config(
            &format!(r#"{{ "peers": [{{ "id": "edge", "key": "{KEY}" }}] }}"#),
            STREAM,
            r#"[{ "bind": "127.0.0.1:8000" }]"#,
        );
        let found = issues(&json);
        let w = at(&found, "link.peers");
        assert_eq!(w.len(), 1, "{found:?}");
        assert!(!w[0].is_error());
        // A listener with the role but no peers.
        let json = config("{}", STREAM, LISTENERS);
        let found = issues(&json);
        assert!(!at(&found, "http.listeners").is_empty(), "{found:?}");
    }

    #[test]
    fn selectors_warn_about_unknown_categories_and_streams() {
        let json = config(
            &format!(
                r#"{{ "peers": [{{ "id": "edge", "key": "{KEY}", "streams": {{ "ids": ["nope"], "categories": ["news", "sport"] }} }}] }}"#
            ),
            STREAM,
            LISTENERS,
        );
        let found = issues(&json);
        assert!(!at(&found, "link.peers[0].streams.ids[0]")[0].is_error());
        assert!(!at(&found, "link.peers[0].streams.categories[1]")[0].is_error());
        assert!(at(&found, "link.peers[0].streams.categories[0]").is_empty());
    }

    #[test]
    fn the_example_config_loads_without_errors() {
        let path = std::path::PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .join("../../examples/link-origin.json");
        let loaded = crate::load_file(path).unwrap();
        assert_eq!(loaded.config.link.peers.len(), 2);
        assert!(
            loaded.warnings.iter().all(|w| !w.is_error()),
            "{:?}",
            loaded.warnings
        );
    }

    #[test]
    fn a_link_output_on_a_multiplex_is_refused() {
        let json = format!(
            r#"{{ "version": 1, "link": {{ "peers": [{{ "id": "edge", "key": "{KEY}" }}] }},
                "multiplexes": [{{ "id": "m", "tsid": 1, "onid": 1, "bitrate_kbps": 10000, "services": [], "outputs": [{{ "type": "link", "id": "l" }}] }}] }}"#
        );
        let found = issues(&json);
        assert!(
            found
                .iter()
                .any(|i| i.is_error() && i.path.ends_with(".type")),
            "{found:?}"
        );
    }
}
