//! Validation of the gammity link (`link`, `link` outputs, the `link` listener role; AD-72):
//! peer ids and keys, the grants, the outputs that offer a stream and the listeners that
//! serve `/link/v1/`.

use std::collections::{HashMap, HashSet};

use super::{ID_RULE, Validator, valid_id};
use crate::model::{
    Config, GammityInput, LinkOutput, LinkPull, LinkShare, LinkSrt, LinkStreams, LinkTransport,
    LinkUpstream, ListenerRole, MAX_LINK_MIRRORS, MAX_LINK_PEERS, MAX_LINK_UPSTREAMS,
    MIN_LINK_KEY_LEN, Output,
};
use crate::secret::Secret;

/// The stages a `gammity` input can ask for inside a cluster.
const GAMMITY_STAGES: [&str; 4] = ["any", "ingest", "transcode", "local"];
/// The warning for a component filter next to a shared archive.
const ARCHIVE_UNFILTERED: &str = "applies to the live transport stream only: the archive (share dvr, dvr_mirror) is served unfiltered; remove dvr and dvr_mirror from the share if the filtered components must not reach the peer";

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
        if let Some(advertise) = &link.advertise
            && !is_base_url(advertise)
        {
            self.error(
                "link.advertise",
                "must be a base address such as https://origin.example:8443 (http or https, a host, no path, user name or query)",
            );
        }
        if link.srt_port.is_some_and(|p| p != 0) && link.srt != LinkSrt::Auto {
            self.warn(
                "link.srt_port",
                format!(
                    "only used with srt: auto (it is {}): no listener of the link runs on it",
                    link.srt.as_str()
                ),
            );
        }
        if let Some(pass) = &link.srt_passphrase {
            self.srt_passphrase("link.srt_passphrase", pass);
            if link.srt_mode() == LinkSrt::Off {
                self.warn(
                    "link.srt_passphrase",
                    "srt is off: the passphrase is not used",
                );
            }
        }
        if link.srt_port.is_some_and(|p| p != 0) && !link.publishes() && c.cluster.is_none() {
            self.warn(
                "link.srt_port",
                "no link.peers and no cluster: nobody may connect, so no SRT listener is started",
            );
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
            if c.cluster
                .as_ref()
                .is_some_and(|cl| cl.node(&peer.id).is_some())
            {
                self.error(
                    &format!("{base}.id"),
                    format!(
                        "{:?} is the id of a cluster node: cluster nodes are link peers implicitly (with keys from the cluster secret), remove this entry",
                        peer.id
                    ),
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
            self.component_filter(&format!("{base}.filter"), &peer.filter, true);
            let archive_shared = peer.shares(LinkShare::Dvr) || peer.shares(LinkShare::DvrMirror);
            let records = c
                .streams
                .iter()
                .any(|s| s.dvr.as_ref().is_some_and(|d| d.enabled));
            if !peer.filter.is_empty() && archive_shared && records {
                self.warn(&format!("{base}.filter"), ARCHIVE_UNFILTERED);
            }
            if let LinkStreams::Selector(sel) = &peer.streams {
                let path = format!("{base}.streams");
                if sel.is_empty() {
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
        self.link_upstreams(c);
        self.link_mirrors(c);
    }

    /// `link.mirrors`: unique ids, upstreams that exist, and a template that can be used for
    /// any number of streams (outputs without an address or path of their own).
    fn link_mirrors(&mut self, c: &Config) {
        if c.link.mirrors.len() > MAX_LINK_MIRRORS {
            self.error(
                "link.mirrors",
                format!(
                    "at most {MAX_LINK_MIRRORS} mirror rules (got {})",
                    c.link.mirrors.len()
                ),
            );
        }
        let mut seen: HashMap<&str, usize> = HashMap::new();
        for (i, m) in c.link.mirrors.iter().enumerate() {
            let base = format!("link.mirrors[{i}]");
            // The rule made from the `take` of an upstream has the reserved id `_node_<id>`;
            // a written rule cannot start with `_`.
            let id = match m.node.made() {
                Some(crate::model::Made::Take(_)) => {
                    m.id.strip_prefix(crate::model::TAKE_RULE_PREFIX)
                        .unwrap_or(&m.id)
                }
                _ => &m.id,
            };
            if !m.node.is_made() && m.id.starts_with('_') {
                self.error(
                    &format!("{base}.id"),
                    "ids that start with _ are reserved for the rules made from the take of an upstream node: choose another id",
                );
            } else if !valid_id(id) {
                self.error(&format!("{base}.id"), ID_RULE);
            } else if let Some(first) = seen.insert(&m.id, i) {
                self.error(
                    &format!("{base}.id"),
                    format!(
                        "mirror rule id {:?} also appears in link.mirrors[{first}]",
                        m.id
                    ),
                );
            }
            self.component_filter(&format!("{base}.filter"), &m.filter, true);
            if m.from.is_empty() {
                self.error(
                    &format!("{base}.from"),
                    "name at least one upstream (link.upstreams[].id) whose catalogue is mirrored",
                );
            }
            let mut named: HashSet<&str> = HashSet::new();
            for (k, id) in m.from.iter().enumerate() {
                let path = format!("{base}.from[{k}]");
                if !named.insert(id) {
                    self.warn(&path, format!("upstream {id:?} is listed twice"));
                    continue;
                }
                if self.cluster_names.own.as_deref() == Some(id.as_str()) {
                    self.error(
                        &path,
                        format!("{id:?} is this node: a node does not mirror itself"),
                    );
                    continue;
                }
                if self.cluster_names.is_node_or_group(id) {
                    // A node or group of the cluster (task 15.5); a name that is both an
                    // upstream and a node or group is reported at the upstream.
                    continue;
                }
                match c.link.upstream(id) {
                    None => {
                        let mut ids: Vec<&str> =
                            c.link.upstreams.iter().map(|u| u.id.as_str()).collect();
                        ids.extend(self.cluster_names.nodes.iter().map(String::as_str));
                        ids.extend(self.cluster_names.groups.iter().map(String::as_str));
                        let (what, where_) = if self.cluster_names.own.is_some() {
                            (
                                "an upstream, a node or a group",
                                "link.upstreams, cluster.nodes or cluster.groups",
                            )
                        } else {
                            ("an upstream", "link.upstreams")
                        };
                        let message = super::unknown_reference(id, what, where_, &ids);
                        self.error(&path, message);
                    }
                    Some(u) if !u.enabled => self.warn(
                        &path,
                        format!("upstream {id:?} is disabled: nothing is mirrored from it"),
                    ),
                    Some(_) => {}
                }
            }
            self.mirror_scope(c, &base, m);
            if let Some(include) = &m.include {
                if include.is_empty() {
                    self.warn(
                        &format!("{base}.include"),
                        "the selector is empty: the rule derives no stream (leave include out to mirror every stream)",
                    );
                }
                for (k, id) in include.ids.iter().enumerate() {
                    if c.stream(id).is_some() {
                        self.warn(
                            &format!("{base}.include.ids[{k}]"),
                            format!(
                                "the configured stream {id:?} wins over the stream this rule derives with the same id"
                            ),
                        );
                    }
                }
            }
            if let crate::model::MirrorOnDemand::On(od) = &m.on_demand {
                self.min(
                    &format!("{base}.on_demand.idle_timeout_s"),
                    od.idle_timeout_s,
                    1,
                );
            }
            let mut ids: HashMap<&str, usize> = HashMap::new();
            for (k, o) in m.outputs.iter().enumerate() {
                let path = format!("{base}.outputs[{k}]");
                if let Some(first) = ids.insert(o.id(), k) {
                    self.error(
                        &format!("{path}.id"),
                        format!(
                            "output id {:?} also appears in {base}.outputs[{first}]",
                            o.id()
                        ),
                    );
                }
                if m.dvr.is_some() && o.id() == "dvr" {
                    self.error(
                        &format!("{path}.id"),
                        "\"dvr\" is the id of the recorder of the archive: choose another id",
                    );
                }
                let own_path = match o {
                    Output::HttpTs(x) => x.path.is_some(),
                    Output::Hls(x) => {
                        self.template_push(&path, x.push.is_some());
                        x.path.is_some()
                    }
                    Output::Dash(x) => {
                        self.template_push(&path, x.push.is_some());
                        x.path.is_some()
                    }
                    Output::Icecast(x) => x.path.is_some(),
                    Output::Preview(x) => x.path.is_some(),
                    _ => {
                        self.error(
                            &format!("{path}.type"),
                            format!(
                                "a mirror rule cannot have {:?} outputs: every derived stream would use the same address; use http_ts, hls, dash, icecast or preview (a link output on a derived stream comes with a later version)",
                                o.kind()
                            ),
                        );
                        continue;
                    }
                };
                if own_path {
                    self.error(
                        &format!("{path}.path"),
                        "every derived stream would get the same path: leave path out (each stream uses the default path of its id)",
                    );
                }
                self.output(&path, &m.id, o);
            }
            if let Some(play) = &m.play {
                self.play_policy(&format!("{base}.play"), play);
            }
            if let Some(dvr) = &m.dvr {
                let path = format!("{base}.dvr");
                self.range(&format!("{path}.segment_s"), dvr.segment_s.into(), 1, 30);
                if dvr.enabled
                    && dvr.retention_h.is_none()
                    && dvr.max_size_gb.is_none()
                    && c.settings.dvr.max_size_gb.is_none()
                {
                    self.error(
                        &path,
                        "set retention_h or max_size_gb (or settings.dvr.max_size_gb): an archive without a limit only stops growing when the disk is full",
                    );
                }
                if dvr.encryption.is_some() {
                    self.hls_encryption(c, &format!("{path}.encryption"));
                }
            }
        }
    }

    /// `link.mirrors[].nodes` (task 15.5): only inside a cluster, naming nodes or groups of
    /// it; a rule that no node would apply is reported.
    fn mirror_scope(&mut self, c: &Config, base: &str, m: &crate::model::LinkMirror) {
        let Some(cluster) = &c.cluster else {
            if !m.nodes.is_empty() {
                self.error(
                    &format!("{base}.nodes"),
                    "scopes the rule to cluster nodes, but there is no cluster section",
                );
            }
            return;
        };
        let mut named: HashSet<&str> = HashSet::new();
        for (k, id) in m.nodes.iter().enumerate() {
            let path = format!("{base}.nodes[{k}]");
            if !named.insert(id) {
                self.warn(&path, format!("{id:?} is listed twice"));
            } else if !self.cluster_names.is_node_or_group(id) {
                let mut ids: Vec<&str> = self
                    .cluster_names
                    .nodes
                    .iter()
                    .map(String::as_str)
                    .collect();
                ids.extend(self.cluster_names.groups.iter().map(String::as_str));
                let message = super::unknown_reference(
                    id,
                    "a node or a group",
                    "cluster.nodes or cluster.groups",
                    &ids,
                );
                self.error(&path, message);
            }
        }
        if m.nodes.is_empty()
            && !cluster
                .nodes
                .iter()
                .any(|n| n.roles.contains(&crate::model::ClusterRole::Deliver))
        {
            self.warn(
                &format!("{base}.nodes"),
                "no node has the role deliver, so no node applies this rule: name the nodes or groups that should",
            );
        }
    }

    /// A template output of a mirror rule must not push: every derived stream would write
    /// to the same destination.
    fn template_push(&mut self, path: &str, push: bool) {
        if push {
            self.error(
                &format!("{path}.push"),
                "every derived stream would push to the same destination: a mirror rule cannot push",
            );
        }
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
        if o.enabled && o.transports == [LinkTransport::Srt] && self.link_srt == LinkSrt::Off {
            self.warn(
                &format!("{base}.transports"),
                "only srt is offered but the SRT of the link is off: peers cannot pull this stream",
            );
        }
    }

    /// Remembers the upstream ids, for the `from` of `gammity` inputs (before the streams are
    /// checked).
    pub(super) fn link_upstream_index(&mut self, c: &Config) {
        self.link_upstreams = c
            .link
            .upstreams
            .iter()
            .map(|u| (u.id.clone(), u.enabled))
            .collect();
        self.link_srt = c.link.srt_mode();
        self.cluster_names = c
            .cluster
            .as_ref()
            .map(|cl| super::ClusterNames {
                own: Some(cl.id.clone()),
                nodes: cl.nodes.iter().map(|n| n.id.clone()).collect(),
                groups: cl.groups.iter().map(|g| g.id.clone()).collect(),
            })
            .unwrap_or_default();
    }

    /// `link.upstreams`: unique ids, a URL without user info, path or query that is `https`
    /// (or explicitly plain), and keys that are long enough.
    fn link_upstreams(&mut self, c: &Config) {
        if c.link.upstreams.len() > MAX_LINK_UPSTREAMS {
            self.error(
                "link.upstreams",
                format!(
                    "at most {MAX_LINK_UPSTREAMS} upstreams (got {})",
                    c.link.upstreams.len()
                ),
            );
        }
        let mut seen: HashMap<&str, usize> = HashMap::new();
        for (i, u) in c.link.upstreams.iter().enumerate() {
            let base = format!("link.upstreams[{i}]");
            if !valid_id(&u.id) {
                self.error(&format!("{base}.id"), ID_RULE);
            } else if let Some(first) = seen.insert(&u.id, i) {
                self.error(
                    &format!("{base}.id"),
                    format!(
                        "upstream id {:?} also appears in link.upstreams[{first}]",
                        u.id
                    ),
                );
            }
            if self.cluster_names.is_node_or_group(&u.id) {
                self.error(
                    &format!("{base}.id"),
                    format!(
                        "{:?} is also a node or group of the cluster: a gammity input could not tell which one it names (cluster nodes are upstreams implicitly)",
                        u.id
                    ),
                );
            }
            self.upstream_fields(&base, u);
        }
    }

    /// The checks every upstream has, whether it is an entry of `link.upstreams` or the
    /// inline form of a `gammity` input.
    fn upstream_fields(&mut self, base: &str, u: &LinkUpstream) {
        self.link_url(&format!("{base}.url"), &u.url, u.allow_plaintext);
        if !valid_id(&u.peer) {
            self.error(
                &format!("{base}.peer"),
                format!("the peer id of this server at the other one: {ID_RULE}"),
            );
        }
        if let Some(publisher) = &u.publisher
            && !valid_id(publisher)
        {
            self.error(&format!("{base}.publisher"), ID_RULE);
        }
        self.link_key(&format!("{base}.key"), &u.key);
        if let Some(pass) = &u.srt_passphrase {
            self.srt_passphrase(&format!("{base}.srt_passphrase"), pass);
        }
        if let Some(previous) = &u.previous_key {
            self.link_key(&format!("{base}.previous_key"), previous);
        }
        if u.srt_latency_ms.is_some() && u.transport == LinkPull::Http {
            self.warn(
                &format!("{base}.srt_latency_ms"),
                "only the SRT transport uses a latency; this upstream's transport is \"http\": ignored",
            );
        }
        if let Some(ms) = u.srt_latency_ms
            && !(20..=10_000).contains(&ms)
        {
            self.error(
                &format!("{base}.srt_latency_ms"),
                "must be from 20 to 10000 milliseconds",
            );
        }
        if let Some(ca) = &u.ca
            && ca.trim().is_empty()
        {
            self.error(&format!("{base}.ca"), "must be the path of a PEM file");
        }
        if let Some(fp) = &u.fingerprint {
            let hex: String = fp.chars().filter(|c| *c != ':').collect();
            if hex.len() != 64 || !hex.chars().all(|c| c.is_ascii_hexdigit()) {
                self.error(
                    &format!("{base}.fingerprint"),
                    "the SHA-256 of the certificate: 64 hex digits (pairs may be separated by :)",
                );
            } else if !u.url.starts_with("https://") {
                self.error(
                    &format!("{base}.fingerprint"),
                    "a certificate fingerprint needs an https:// url",
                );
            }
        }
    }

    /// The base URL of an upstream: `https://host[:port]`, nothing else (`http://` only with
    /// `allow_plaintext`).
    fn link_url(&mut self, path: &str, url: &str, allow_plaintext: bool) {
        let (secure, rest) = if let Some(rest) = url.strip_prefix("https://") {
            (true, rest)
        } else if let Some(rest) = url.strip_prefix("http://") {
            (false, rest)
        } else {
            self.error(
                path,
                "must be an https:// URL, for example https://hq.example.net:8443",
            );
            return;
        };
        let authority = rest.trim_end_matches('/');
        if authority.is_empty()
            || authority.contains(['/', '?', '#', '@'])
            || url.chars().any(|c| c.is_whitespace() || c.is_control())
        {
            self.error(
                path,
                "must be just the scheme, host and optional port: no user info, path or query",
            );
        } else if !secure && !allow_plaintext {
            self.error(
                path,
                "plain http:// is refused: use https://, or set allow_plaintext for a private network",
            );
        }
    }

    /// A `gammity` input: `from` (existing upstreams) or the inline upstream, not both.
    pub(super) fn gammity_input(&mut self, base: &str, i: &GammityInput) {
        self.component_filter(&format!("{base}.filter"), &i.filter, true);
        let inline_field = i.peer.is_some()
            || i.key.is_some()
            || i.previous_key.is_some()
            || i.publisher.is_some()
            || i.allow_plaintext
            || i.ca.is_some();
        if i.is_inline() {
            if !i.from.is_empty() {
                self.error(
                    &format!("{base}.from"),
                    "give either from (named upstreams) or url (an inline upstream), not both",
                );
            }
            if i.peer.is_none() {
                self.error(
                    &format!("{base}.peer"),
                    "the inline form needs the peer id of this server at the other one",
                );
            }
            if i.key.is_none() {
                self.error(&format!("{base}.key"), "the inline form needs the key");
            }
            if let Some(upstream) = i.inline_upstream("x") {
                // The same checks as an entry of `link.upstreams` (the id is made up).
                if i.peer.is_some() && i.key.is_some() {
                    self.upstream_fields(base, &upstream);
                } else {
                    self.link_url(
                        &format!("{base}.url"),
                        &upstream.url,
                        upstream.allow_plaintext,
                    );
                }
            }
        } else {
            if i.from.is_empty() {
                self.error(
                    &format!("{base}.from"),
                    "name at least one upstream (link.upstreams[].id), or give an inline url",
                );
            }
            if inline_field {
                self.error(
                    &format!("{base}.url"),
                    "peer, key, previous_key, publisher, allow_plaintext and ca belong to the inline form: set url too, or use from",
                );
            }
        }
        let mut named: HashSet<&str> = HashSet::new();
        for (k, id) in i.from.iter().enumerate() {
            let path = format!("{base}.from[{k}]");
            if !named.insert(id) {
                self.warn(&path, format!("upstream {id:?} is listed twice"));
                continue;
            }
            if self.cluster_names.own.as_deref() == Some(id.as_str()) {
                self.error(
                    &path,
                    format!("{id:?} is this node: a node does not pull from itself"),
                );
                continue;
            }
            if self.cluster_names.is_node_or_group(id) {
                // A node or group of the cluster (task 15.4); a name that is both an upstream
                // and a node is reported at the upstream.
                continue;
            }
            match self.link_upstreams.iter().find(|(u, _)| u == id) {
                None => {
                    let mut ids: Vec<&str> =
                        self.link_upstreams.iter().map(|u| u.0.as_str()).collect();
                    ids.extend(self.cluster_names.nodes.iter().map(String::as_str));
                    ids.extend(self.cluster_names.groups.iter().map(String::as_str));
                    let (what, where_) = if self.cluster_names.own.is_some() {
                        (
                            "an upstream, a node or a group",
                            "link.upstreams, cluster.nodes or cluster.groups",
                        )
                    } else {
                        ("an upstream", "link.upstreams")
                    };
                    let message = super::unknown_reference(id, what, where_, &ids);
                    self.error(&path, message);
                }
                Some((_, false)) => self.warn(
                    &path,
                    format!("upstream {id:?} is disabled: it is never pulled from"),
                ),
                Some(_) => {}
            }
        }
        if let Some(stream) = &i.stream
            && !valid_id(stream)
        {
            self.error(&format!("{base}.stream"), ID_RULE);
        }
        if let Some(stage) = &i.stage {
            let path = format!("{base}.stage");
            if !GAMMITY_STAGES.contains(&stage.as_str()) {
                self.error(
                    &path,
                    format!("must be one of {}", GAMMITY_STAGES.join(", ")),
                );
            } else if !i
                .from
                .iter()
                .any(|p| self.cluster_names.is_node_or_group(p))
            {
                self.warn(
                    &path,
                    "only applies when from names nodes or groups of the cluster: ignored",
                );
            }
        }
        if i.latency_ms.is_some() && i.transport == LinkPull::Http {
            self.warn(
                &format!("{base}.latency_ms"),
                "only the SRT transport uses a latency; the transport is \"http\": ignored",
            );
        }
    }

    /// A link SRT passphrase: a valid reference, 10 to 79 characters.
    fn srt_passphrase(&mut self, path: &str, pass: &Secret) {
        self.secret(path, pass);
        if let Some(literal) = pass.literal()
            && !(10..=79).contains(&literal.chars().count())
        {
            self.error(path, "must be between 10 and 79 characters long");
        }
    }

    /// With `srt: outputs`: says why a stream whose `link` output offers SRT is not offered
    /// over SRT (no `srt` listener output a subscriber can call, or one with another
    /// passphrase than `link.srt_passphrase`).
    fn srt_output_offer(
        &mut self,
        base: &str,
        i: usize,
        s: &crate::model::Stream,
        c: &Config,
        only_srt: bool,
    ) {
        let link_pass = c.link.srt_passphrase.as_ref();
        if crate::model::link_srt_output(s, link_pass).is_some() {
            return;
        }
        let callable = s.outputs.iter().enumerate().find_map(|(k, o)| match o {
            Output::Srt(srt) if crate::model::srt_output_callable(srt) => Some((k, srt)),
            _ => None,
        });
        match callable {
            Some((k, srt)) => {
                let why = match (srt.passphrase.is_some(), link_pass.is_some()) {
                    (true, false) => "has a passphrase but link.srt_passphrase is empty",
                    (false, true) => "has no passphrase but link.srt_passphrase is set",
                    _ => "has another passphrase than link.srt_passphrase",
                };
                self.warn(
                    &format!("streams[{i}].outputs[{k}].passphrase"),
                    format!(
                        "{why}: the link does not offer this stream over SRT (subscribers pull it over HTTP-TS); use the link SRT passphrase here"
                    ),
                );
            }
            None if only_srt => {
                self.warn(
                    &format!("{base}.transports"),
                    "only srt is offered, but with srt: outputs the stream needs an srt output in listener mode: peers cannot pull this stream",
                );
            }
            None => {}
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
                let archive_shared = link.share.as_ref().is_none_or(|sh| {
                    sh.contains(&LinkShare::Dvr) || sh.contains(&LinkShare::DvrMirror)
                });
                if !link.filter.is_empty()
                    && archive_shared
                    && s.dvr.as_ref().is_some_and(|d| d.enabled)
                {
                    self.warn(&format!("{base}.filter"), ARCHIVE_UNFILTERED);
                }
                if c.link.srt_mode() == LinkSrt::Outputs
                    && link.enabled
                    && link.transports.contains(&LinkTransport::Srt)
                {
                    self.srt_output_offer(&base, i, s, c, link.transports == [LinkTransport::Srt]);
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

/// Whether `url` is `http(s)://host[:port]` and nothing more (a trailing `/` is fine).
fn is_base_url(url: &str) -> bool {
    let Some(rest) = url
        .strip_prefix("https://")
        .or_else(|| url.strip_prefix("http://"))
    else {
        return false;
    };
    let rest = rest.strip_suffix('/').unwrap_or(rest);
    !rest.is_empty()
        && !rest.starts_with(':')
        && !rest.contains(['/', '?', '#', '@'])
        && !rest.chars().any(char::is_whitespace)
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
    fn the_advertise_address_is_a_base_url() {
        for good in [
            "https://origin.example:8443",
            "http://10.0.0.5:8000/",
            "https://[::1]:8443",
        ] {
            let json = config(&format!(r#"{{ "advertise": "{good}" }}"#), "[]", LISTENERS);
            assert!(
                at(&issues(&json), "link.advertise").is_empty(),
                "{good} is fine"
            );
        }
        for bad in [
            "origin.example:8443",
            "ftp://origin.example",
            "https://origin.example/x",
            "https://u@origin.example",
            "https://",
        ] {
            let json = config(&format!(r#"{{ "advertise": "{bad}" }}"#), "[]", LISTENERS);
            assert_eq!(
                at(&issues(&json), "link.advertise").len(),
                1,
                "{bad} is refused"
            );
        }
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

    fn pulling(upstreams: &str, input: &str) -> Vec<Issue> {
        issues(&format!(
            r#"{{ "version": 1, "http": {{ "listeners": [{{ "bind": "127.0.0.1:8000" }}] }}, "link": {{ "upstreams": {upstreams} }},
                "streams": [{{ "id": "ch1", "inputs": [{input}] }}] }}"#
        ))
    }

    fn upstream(extra: &str) -> String {
        format!(
            r#"{{ "id": "hq", "url": "https://hq.example.net:8443", "peer": "edge", "key": "{KEY}" {extra} }}"#
        )
    }

    #[test]
    fn a_good_subscriber_is_clean() {
        let found = pulling(
            &format!(
                "[{}]",
                upstream(
                    r#", "publisher": "origin", "previous_key": "k2k2k2k2k2k2k2k2k2k2k2k2k2k2k2k2k2""#
                )
            ),
            r#"{ "type": "gammity", "id": "g", "from": ["hq"], "stream": "news" }"#,
        );
        assert!(found.is_empty(), "{found:?}");
        let found = pulling(
            "[]",
            &format!(
                r#"{{ "type": "gammity", "id": "g", "url": "https://other.example.net", "peer": "edge", "key": "{KEY}" }}"#
            ),
        );
        assert!(found.is_empty(), "{found:?}");
    }

    #[test]
    fn upstream_urls_and_keys_are_checked() {
        let bad = |extra: &str| {
            let u =
                format!(r#"[{{ "id": "hq", "url": "{extra}", "peer": "edge", "key": "{KEY}" }}]"#);
            pulling(&u, r#"{ "type": "file", "id": "f", "path": "/x.ts" }"#)
        };
        for url in [
            "http://hq.example.net",
            "ftp://hq.example.net",
            "https://user:pw@hq.example.net",
            "https://hq.example.net/path",
            "https://hq.example.net?x=1",
            "https://",
            "hq.example.net",
        ] {
            let found = bad(url);
            assert!(
                at(&found, "link.upstreams[0].url")[0].is_error(),
                "{url}: {found:?}"
            );
        }
        assert!(bad("https://hq.example.net:8443/").is_empty());
        let found = pulling(
            &format!(
                "[{}]",
                upstream(r#", "allow_plaintext": true"#).replace("https", "http")
            ),
            r#"{ "type": "file", "id": "f", "path": "/x.ts" }"#,
        );
        assert!(found.is_empty(), "{found:?}");
        // Keys, ids, the transport.
        let found = pulling(
            &format!(
                r#"[{}, {}, {{ "id": "Bad", "url": "https://x.example.net", "peer": "Bad Peer", "key": "short", "transport": "srt" }}]"#,
                upstream(""),
                upstream("")
            ),
            r#"{ "type": "file", "id": "f", "path": "/x.ts" }"#,
        );
        assert!(
            at(&found, "link.upstreams[1].id")[0].is_error(),
            "{found:?}"
        );
        for path in [
            "link.upstreams[2].id",
            "link.upstreams[2].peer",
            "link.upstreams[2].key",
        ] {
            assert!(at(&found, path)[0].is_error(), "{path}: {found:?}");
        }
    }

    #[test]
    fn the_srt_transport_is_accepted_and_its_latency_is_checked() {
        // SRT on an upstream and on an input.
        let found = pulling(
            &format!(
                "[{}]",
                upstream(r#", "transport": "srt", "srt_latency_ms": 300"#)
            ),
            r#"{ "type": "gammity", "id": "g", "from": ["hq"], "transport": "srt", "latency_ms": 400 }"#,
        );
        assert!(found.is_empty(), "{found:?}");
        // A latency SRT does not take.
        let found = pulling(
            &format!("[{}]", upstream(r#", "srt_latency_ms": 5"#)),
            r#"{ "type": "gammity", "id": "g", "from": ["hq"] }"#,
        );
        assert!(
            at(&found, "link.upstreams[0].srt_latency_ms")[0].is_error(),
            "{found:?}"
        );
        // A latency next to HTTP does nothing: said, not refused.
        let found = pulling(
            &format!(
                "[{}]",
                upstream(r#", "transport": "http", "srt_latency_ms": 300"#)
            ),
            r#"{ "type": "gammity", "id": "g", "from": ["hq"], "transport": "http", "latency_ms": 300 }"#,
        );
        for path in [
            "link.upstreams[0].srt_latency_ms",
            "streams[0].inputs[0].latency_ms",
        ] {
            let w = at(&found, path);
            assert_eq!(w.len(), 1, "{path}: {found:?}");
            assert!(!w[0].is_error(), "{path}");
        }
    }

    #[test]
    fn the_srt_mode_and_the_link_passphrase_are_checked() {
        const PASS: &str = "cluster-srt-passphrase-1";
        let peers = format!(r#""peers": [{{ "id": "edge", "key": "{KEY}" }}]"#);
        let stream = |outputs: &str| {
            format!(
                r#"[{{ "id": "ch1", "inputs": [{{ "type": "udp", "id": "in", "address": "239.255.0.1", "port": 5000 }}],
                    "outputs": [{{ "type": "link", "id": "l" }} {outputs}] }}]"#
            )
        };
        let srt = |extra: &str| {
            format!(r#", {{ "type": "srt", "id": "s", "mode": "listener", "port": 9300 {extra} }}"#)
        };
        // A passphrase of the right length and a matching output: clean.
        let json = config(
            &format!(r#"{{ {peers}, "srt": "outputs", "srt_passphrase": "{PASS}" }}"#),
            &stream(&srt(&format!(r#", "passphrase": "{PASS}""#))),
            LISTENERS,
        );
        let found = issues(&json);
        assert!(found.is_empty(), "{found:?}");
        // Too short: an error.
        let json = config(
            &format!(r#"{{ {peers}, "srt_passphrase": "short" }}"#),
            &stream(""),
            LISTENERS,
        );
        let found = issues(&json);
        assert!(at(&found, "link.srt_passphrase")[0].is_error(), "{found:?}");
        // An output with another passphrase: a warning on that output.
        let json = config(
            &format!(r#"{{ {peers}, "srt": "outputs", "srt_passphrase": "{PASS}" }}"#),
            &stream(&srt(r#", "passphrase": "another-passphrase""#)),
            LISTENERS,
        );
        let found = issues(&json);
        let w = at(&found, "streams[0].outputs[1].passphrase");
        assert_eq!(w.len(), 1, "{found:?}");
        assert!(!w[0].is_error() && w[0].message.contains("HTTP-TS"));
        // A fixed port is only for auto.
        let json = config(
            &format!(r#"{{ {peers}, "srt": "outputs", "srt_port": 9100 }}"#),
            &stream(&srt("")),
            LISTENERS,
        );
        let found = issues(&json);
        assert_eq!(at(&found, "link.srt_port").len(), 1, "{found:?}");
        // Only SRT offered, outputs mode, no SRT output: nobody can pull it.
        let json = config(
            &format!(r#"{{ {peers}, "srt": "outputs" }}"#),
            r#"[{ "id": "ch1", "inputs": [{ "type": "udp", "id": "in", "address": "239.255.0.1", "port": 5000 }],
                "outputs": [{ "type": "link", "id": "l", "transports": ["srt"] }] }]"#,
            LISTENERS,
        );
        let found = issues(&json);
        assert_eq!(
            at(&found, "streams[0].outputs[0].transports").len(),
            1,
            "{found:?}"
        );
        // An upstream's passphrase is checked too.
        let json = config(
            r#"{ "upstreams": [{ "id": "hq", "url": "https://hq.example.net", "peer": "e",
                 "key": "0123456789abcdef0123456789abcdef", "srt_passphrase": "short" }] }"#,
            "[]",
            LISTENERS,
        );
        let found = issues(&json);
        assert!(
            at(&found, "link.upstreams[0].srt_passphrase")[0].is_error(),
            "{found:?}"
        );
    }

    #[test]
    fn the_srt_port_needs_peers_and_a_link_output_that_offers_it() {
        let streams = |transports: &str| {
            format!(
                r#"[{{ "id": "ch1", "inputs": [{{ "type": "udp", "id": "in", "address": "239.255.0.1", "port": 5000 }}],
                    "outputs": [{{ "type": "link", "id": "l", "transports": {transports} }}] }}]"#
            )
        };
        // A port and peers, the default transports: clean.
        let json = config(
            &format!(r#"{{ "srt_port": 9100, "peers": [{{ "id": "edge", "key": "{KEY}" }}] }}"#),
            &streams(r#"["http", "srt"]"#),
            LISTENERS,
        );
        let found = issues(&json);
        assert!(found.is_empty(), "{found:?}");
        // A port without peers: nobody can connect.
        let json = config(
            r#"{ "srt_port": 9100 }"#,
            STREAM,
            r#"[{ "bind": "127.0.0.1:8000" }]"#,
        );
        let found = issues(&json);
        let w = at(&found, "link.srt_port");
        assert_eq!(w.len(), 1, "{found:?}");
        assert!(!w[0].is_error());
        // Without a port the listener picks one by itself: clean.
        let json = config(
            &format!(r#"{{ "peers": [{{ "id": "edge", "key": "{KEY}" }}] }}"#),
            &streams(r#"["srt"]"#),
            LISTENERS,
        );
        let found = issues(&json);
        assert!(found.is_empty(), "{found:?}");
        // An output that offers only SRT while the listener is off offers nothing.
        let json = config(
            &format!(r#"{{ "srt_port": 0, "peers": [{{ "id": "edge", "key": "{KEY}" }}] }}"#),
            &streams(r#"["srt"]"#),
            LISTENERS,
        );
        let found = issues(&json);
        let w = at(&found, "streams[0].outputs[0].transports");
        assert_eq!(w.len(), 1, "{found:?}");
        assert!(!w[0].is_error());
        // With the port set it is fine.
        let json = config(
            &format!(r#"{{ "srt_port": 9100, "peers": [{{ "id": "edge", "key": "{KEY}" }}] }}"#),
            &streams(r#"["srt"]"#),
            LISTENERS,
        );
        assert!(issues(&json).is_empty());
        // The UDP port is not shared with an SRT listener output.
        let json = config(
            &format!(r#"{{ "srt_port": 9100, "peers": [{{ "id": "edge", "key": "{KEY}" }}] }}"#),
            r#"[{ "id": "ch1", "inputs": [{ "type": "udp", "id": "in", "address": "239.255.0.1", "port": 5000 }],
                "outputs": [{ "type": "srt", "id": "s", "mode": "listener", "port": 9100 }] }]"#,
            LISTENERS,
        );
        let found = issues(&json);
        assert!(
            found
                .iter()
                .any(|i| i.is_error() && i.message.contains("9100")),
            "{found:?}"
        );
    }

    #[test]
    fn a_gammity_input_needs_exactly_one_way_to_name_its_upstream() {
        let ups = format!("[{}]", upstream(""));
        // Neither.
        let found = pulling(&ups, r#"{ "type": "gammity", "id": "g" }"#);
        assert!(
            at(&found, "streams[0].inputs[0].from")[0].is_error(),
            "{found:?}"
        );
        // Both.
        let found = pulling(
            &ups,
            &format!(
                r#"{{ "type": "gammity", "id": "g", "from": ["hq"], "url": "https://o.example.net", "peer": "e", "key": "{KEY}" }}"#
            ),
        );
        assert!(
            at(&found, "streams[0].inputs[0].from")[0].is_error(),
            "{found:?}"
        );
        // An unknown upstream, a disabled one, a duplicate.
        let found = pulling(
            &format!(
                r#"[{}, {}]"#,
                upstream(""),
                upstream(r#", "enabled": false"#).replace(r#""hq""#, r#""off""#)
            ),
            r#"{ "type": "gammity", "id": "g", "from": ["ghost", "off", "hq", "hq"] }"#,
        );
        assert!(
            at(&found, "streams[0].inputs[0].from[0]")[0].is_error(),
            "{found:?}"
        );
        assert!(!at(&found, "streams[0].inputs[0].from[1]")[0].is_error());
        assert!(!at(&found, "streams[0].inputs[0].from[3]")[0].is_error());
        // The inline form needs peer and key, and a url that passes the same checks.
        let found = pulling(
            "[]",
            r#"{ "type": "gammity", "id": "g", "url": "https://user@o.example.net" }"#,
        );
        for path in ["peer", "key", "url"] {
            assert!(
                at(&found, &format!("streams[0].inputs[0].{path}"))[0].is_error(),
                "{path}: {found:?}"
            );
        }
        // Inline fields without the inline url.
        let found = pulling(
            &ups,
            r#"{ "type": "gammity", "id": "g", "from": ["hq"], "peer": "e" }"#,
        );
        assert!(
            at(&found, "streams[0].inputs[0].url")[0].is_error(),
            "{found:?}"
        );
    }

    #[test]
    fn the_edge_example_loads_without_errors() {
        let path = std::path::PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .join("../../examples/link-edge.json");
        let loaded = crate::load_file(path).unwrap();
        assert_eq!(loaded.config.link.upstreams.len(), 2);
        assert!(
            loaded.warnings.iter().all(|w| !w.is_error()),
            "{:?}",
            loaded.warnings
        );
    }

    fn mirrors(rules: &str) -> Vec<Issue> {
        issues(&format!(
            r#"{{ "version": 1, "http": {{ "listeners": [{{ "bind": "127.0.0.1:8000" }}] }}, "link": {{ "upstreams": [
                {{ "id": "hq", "url": "https://hq.example.net", "peer": "edge", "key": "{KEY}" }},
                {{ "id": "off", "url": "https://off.example.net", "peer": "edge", "key": "{KEY}", "enabled": false }}
            ], "mirrors": {rules} }},
            "streams": [{{ "id": "ch1", "inputs": [{{ "type": "udp", "id": "in", "address": "239.255.0.1", "port": 5000 }}] }}] }}"#
        ))
    }

    #[test]
    fn a_good_mirror_rule_is_clean() {
        let found = mirrors(
            r#"[{ "id": "all", "from": ["hq"], "include": { "categories": ["news"] },
                 "outputs": [{ "type": "hls", "id": "hls" }, { "type": "http_ts", "id": "http" }],
                 "on_demand": { "idle_timeout_s": 30 } }]"#,
        );
        assert!(found.is_empty(), "{found:?}");
    }

    #[test]
    fn mirror_rules_refuse_unknown_upstreams_paths_and_addressed_outputs() {
        let found = mirrors(
            r#"[{ "id": "a", "from": ["nope", "off"] },
                { "id": "a", "from": [] },
                { "id": "b", "from": ["hq"], "include": { "ids": ["ch1"] },
                  "outputs": [{ "type": "hls", "id": "h", "path": "/x" },
                              { "type": "udp", "id": "u", "address": "239.0.0.1", "port": 1 },
                              { "type": "http_ts", "id": "h" }] }]"#,
        );
        let errors: Vec<&str> = found
            .iter()
            .filter(|i| i.is_error())
            .map(|i| i.path.as_str())
            .collect();
        for path in [
            "link.mirrors[0].from[0]",
            "link.mirrors[1].id",
            "link.mirrors[1].from",
            "link.mirrors[2].outputs[0].path",
            "link.mirrors[2].outputs[1].type",
            "link.mirrors[2].outputs[2].id",
        ] {
            assert!(errors.contains(&path), "{path} in {found:?}");
        }
        let warnings: Vec<&str> = found
            .iter()
            .filter(|i| !i.is_error())
            .map(|i| i.path.as_str())
            .collect();
        assert!(warnings.contains(&"link.mirrors[0].from[1]"), "{found:?}");
        assert!(
            warnings.contains(&"link.mirrors[2].include.ids[0]"),
            "a configured stream wins: {found:?}"
        );
    }

    #[test]
    fn mirror_templates_refuse_push_and_link_outputs() {
        let found = mirrors(
            r#"[{ "id": "p", "from": ["hq"], "outputs": [
                { "type": "hls", "id": "h", "push": { "url": "https://cdn.example.net/up" } },
                { "type": "dash", "id": "d", "push": { "url": "https://cdn.example.net/up" } },
                { "type": "link", "id": "l" }
            ] }]"#,
        );
        let errors: Vec<&str> = found
            .iter()
            .filter(|i| i.is_error())
            .map(|i| i.path.as_str())
            .collect();
        for path in [
            "link.mirrors[0].outputs[0].push",
            "link.mirrors[0].outputs[1].push",
            "link.mirrors[0].outputs[2].type",
        ] {
            assert!(errors.contains(&path), "{path} in {found:?}");
        }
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

    /// A config of node `a` of a cluster `a`, `b`, `c` with the group `origins` (b, c),
    /// optional link upstreams and peers, and one stream pulling with `input`.
    fn in_cluster(link: &str, input: &str) -> Vec<Issue> {
        let json = format!(
            r#"{{ "version": 1,
                "http": {{ "listeners": [{{ "bind": "127.0.0.1:8000" }}, {{ "bind": "0.0.0.0:9000", "roles": ["cluster"] }}] }},
                "cluster": {{ "id": "a", "secret": "cluster-secret-0123456789abcdef-0123", "allow_plaintext": true,
                    "nodes": [{{ "id": "a", "url": "http://127.0.0.1:9000" }}, {{ "id": "b", "url": "http://127.0.0.1:9001" }},
                              {{ "id": "c", "url": "http://127.0.0.1:9002" }}],
                    "groups": [{{ "id": "origins", "nodes": ["b", "c"] }}] }},
                "link": {link},
                "streams": [{{ "id": "ch1", "inputs": [{{ "type": "gammity", "id": "g" {input} }}] }}] }}"#
        );
        issues(&json)
    }

    #[test]
    fn inside_a_cluster_from_names_nodes_and_groups() {
        let found = in_cluster("{}", r#", "from": ["b", "origins"], "stage": "local""#);
        assert!(found.iter().all(|i| !i.is_error()), "{found:?}");
        // Unknown names say where names come from.
        let found = in_cluster("{}", r#", "from": ["ghost"]"#);
        let e = at(&found, "streams[0].inputs[0].from[0]");
        assert!(e[0].is_error(), "{found:?}");
        assert!(e[0].message.contains("cluster.nodes"), "{e:?}");
        // This node itself.
        let found = in_cluster("{}", r#", "from": ["a"]"#);
        assert!(at(&found, "streams[0].inputs[0].from[0]")[0].is_error());
        // A stage that does not exist; one that applies to nothing.
        let found = in_cluster("{}", r#", "from": ["b"], "stage": "decode""#);
        assert!(
            at(&found, "streams[0].inputs[0].stage")[0].is_error(),
            "{found:?}"
        );
    }

    #[test]
    fn a_name_that_is_both_an_upstream_and_a_node_is_an_error() {
        let link = format!(
            r#"{{ "upstreams": [{{ "id": "b", "url": "https://b.example.net", "peer": "a", "key": "{KEY}" }},
                {{ "id": "origins", "url": "https://o.example.net", "peer": "a", "key": "{KEY}" }}] }}"#
        );
        let found = in_cluster(&link, r#", "from": ["b"]"#);
        assert!(
            at(&found, "link.upstreams[0].id")[0].is_error(),
            "{found:?}"
        );
        assert!(
            at(&found, "link.upstreams[1].id")[0].is_error(),
            "{found:?}"
        );
    }

    #[test]
    fn a_cluster_node_is_never_a_configured_link_peer() {
        let link = format!(
            r#"{{ "peers": [{{ "id": "b", "key": "{KEY}" }}, {{ "id": "edge", "key": "{KEY}" }}] }}"#
        );
        let found = in_cluster(&link, r#", "from": ["b"]"#);
        assert!(at(&found, "link.peers[0].id")[0].is_error(), "{found:?}");
        assert!(at(&found, "link.peers[1].id").is_empty(), "{found:?}");
    }

    #[test]
    fn outside_a_cluster_a_stage_is_ignored_with_a_warning() {
        let found = pulling(
            &format!("[{}]", upstream("")),
            r#"{ "type": "gammity", "id": "g", "from": ["hq"], "stage": "ingest" }"#,
        );
        let w = at(&found, "streams[0].inputs[0].stage");
        assert!(!w.is_empty() && !w[0].is_error(), "{found:?}");
    }

    #[test]
    fn inside_a_cluster_a_mirror_rule_names_nodes_and_groups_and_scopes_itself() {
        let ok = |rule: &str| {
            in_cluster(
                &format!(r#"{{ "mirrors": [{rule}] }}"#),
                r#", "from": ["b"]"#,
            )
        };
        // Nodes, groups and a scope.
        let found = ok(r#"{ "id": "m", "from": ["b", "origins"], "nodes": ["a", "origins"] }"#);
        assert!(
            found
                .iter()
                .all(|i| !i.is_error() && !i.path.starts_with("link")),
            "{found:?}"
        );
        // Unknown names say where names come from; this node is no source.
        let found = ok(r#"{ "id": "m", "from": ["ghost", "a"], "nodes": ["ghost"] }"#);
        let e = at(&found, "link.mirrors[0].from[0]");
        assert!(
            e[0].is_error() && e[0].message.contains("cluster.nodes"),
            "{found:?}"
        );
        assert!(
            at(&found, "link.mirrors[0].from[1]")[0].is_error(),
            "{found:?}"
        );
        let e = at(&found, "link.mirrors[0].nodes[0]");
        assert!(
            e[0].is_error() && e[0].message.contains("cluster.groups"),
            "{found:?}"
        );
        // Without `nodes` and without a deliver node the rule would be applied nowhere.
        let found = ok(r#"{ "id": "m", "from": ["b"] }"#);
        let w = at(&found, "link.mirrors[0].nodes");
        assert!(!w.is_empty() && !w[0].is_error(), "{found:?}");
    }

    #[test]
    fn outside_a_cluster_a_mirror_scope_is_an_error() {
        let found = mirrors(r#"[{ "id": "m", "from": ["hq"], "nodes": ["a"] }]"#);
        assert!(
            at(&found, "link.mirrors[0].nodes")[0].is_error(),
            "{found:?}"
        );
    }
}
