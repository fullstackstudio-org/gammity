//! Validation of the cluster section (`cluster`, AD-44..AD-47): node and group ids, roles
//! against groups, the number of controller candidates, transport security and the
//! listeners with the `cluster` role.

use std::collections::HashMap;

use super::ui::is_origin_like;
use super::{ID_RULE, Validator, valid_id};
use crate::model::{
    Cluster, ClusterRole, ClusterTransport, Config, DvrFallback, ListenerRole, MAX_BALANCER_ZONES,
    MAX_CLUSTER_NODES, MAX_DVR_REPLICAS, MAX_GPU_UPGRADE_AFTER_S, MAX_LEASE_MS,
    MAX_PLACEMENT_PRIORITY, MAX_STANDBY_DEAD_AFTER_MS, MAX_STANDBY_PREEMPT_DELAY_MS,
    MAX_STANDBY_WITNESSES, MAX_TRANSPORT_RULES, MIN_CLUSTER_SECRET_LEN, MIN_GPU_UPGRADE_AFTER_S,
    MIN_LEASE_MS, MIN_STANDBY_DEAD_AFTER_MS, WitnessTarget, ZONE_SELECTOR,
};
use crate::secret::Secret;

/// A literal cluster secret shorter than this gets a warning.
const GOOD_SECRET_LEN: usize = 32;

/// Whether `url` can be the base of redirects: scheme, host, optional port, optional path
/// prefix of plain characters; no query, fragment, user info or `..`.
fn valid_play_url(url: &str) -> bool {
    let Some(rest) = url
        .strip_prefix("https://")
        .or_else(|| url.strip_prefix("http://"))
    else {
        return false;
    };
    let (authority, path) = rest.split_once('/').map_or((rest, ""), |(a, p)| (a, p));
    !authority.is_empty()
        && !authority.contains(['@', '?', '#', ' '])
        && !authority.starts_with(':')
        && path
            .chars()
            .all(|c| c.is_ascii_graphic() && !matches!(c, '?' | '#' | '\\'))
        && !path.split('/').any(|seg| seg == ".." || seg == ".")
}

impl Validator {
    pub(super) fn cluster(&mut self, c: &Config) {
        let has_cluster_listener = c
            .http
            .listeners
            .iter()
            .any(|l| l.roles.contains(&ListenerRole::Cluster));
        self.stream_nodes(c);
        self.placements(c);
        self.output_standby(c);
        let Some(cluster) = &c.cluster else {
            if has_cluster_listener {
                self.warn(
                    "http.listeners",
                    "a listener has the cluster role but there is no cluster section: it serves nothing on /cluster/v1/",
                );
            }
            return;
        };
        if !has_cluster_listener {
            self.error(
                "http.listeners",
                "the cluster needs a listener with the cluster role: the other nodes poll /cluster/v1/ on it",
            );
        }
        self.cluster_secrets(cluster);
        self.cluster_nodes(cluster);
        self.cluster_groups(cluster);
        self.cluster_sync(cluster);
        self.cluster_transport(c, cluster);
        self.transport_rules(c, cluster);
        self.dvr_fallback(c, cluster);
        self.node_dvr(c, cluster);
        self.balancer(c, cluster);
        self.cluster_standby(c, cluster);
        self.range(
            "cluster.dead_after_ms",
            cluster.dead_after_ms.into(),
            1000,
            600_000,
        );
        self.range(
            "cluster.lease_ms",
            cluster.lease_ms.into(),
            MIN_LEASE_MS.into(),
            MAX_LEASE_MS.into(),
        );
        self.range(
            "cluster.scheduler.gpu_upgrade_after_s",
            cluster.scheduler.gpu_upgrade_after_s.into(),
            MIN_GPU_UPGRADE_AFTER_S.into(),
            MAX_GPU_UPGRADE_AFTER_S.into(),
        );
    }

    fn cluster_secret(&mut self, path: &str, secret: &Secret) {
        self.secret(path, secret);
        if let Some(text) = secret.literal() {
            let len = text.len();
            if len < MIN_CLUSTER_SECRET_LEN {
                self.error(
                    path,
                    format!(
                        "must be at least {MIN_CLUSTER_SECRET_LEN} characters (better {GOOD_SECRET_LEN} or more random characters)"
                    ),
                );
            } else if len < GOOD_SECRET_LEN {
                self.warn(
                    path,
                    format!("use at least {GOOD_SECRET_LEN} random characters"),
                );
            }
        }
    }

    fn cluster_secrets(&mut self, cluster: &Cluster) {
        self.cluster_secret("cluster.secret", &cluster.secret);
        if let Some(previous) = &cluster.previous_secret {
            self.cluster_secret("cluster.previous_secret", previous);
            if previous.raw() == cluster.secret.raw() {
                self.warn(
                    "cluster.previous_secret",
                    "is the same as cluster.secret: remove it when the rotation is done",
                );
            }
        }
        if let Some(next) = &cluster.next_secret {
            self.cluster_secret("cluster.next_secret", next);
            if next.raw() == cluster.secret.raw() {
                self.warn(
                    "cluster.next_secret",
                    "is the same as cluster.secret: remove it, the rotation to it is done",
                );
            }
            if cluster.previous_secret.is_some() {
                self.warn(
                    "cluster.next_secret",
                    "previous_secret and next_secret together mean two rotations at once: finish one first",
                );
            }
        }
    }

    fn cluster_nodes(&mut self, cluster: &Cluster) {
        if !valid_id(&cluster.id) {
            self.error("cluster.id", ID_RULE);
        } else if cluster.own().is_none() {
            self.error(
                "cluster.id",
                format!(
                    "{:?} is not in cluster.nodes: list this node there as well",
                    cluster.id
                ),
            );
        }
        if cluster.nodes.is_empty() {
            self.error("cluster.nodes", "must list at least this node");
        } else if cluster.nodes.len() > MAX_CLUSTER_NODES {
            self.error(
                "cluster.nodes",
                format!(
                    "at most {MAX_CLUSTER_NODES} nodes (got {})",
                    cluster.nodes.len()
                ),
            );
        }
        let mut seen: HashMap<&str, usize> = HashMap::new();
        let mut urls: HashMap<String, usize> = HashMap::new();
        for (i, node) in cluster.nodes.iter().enumerate() {
            let base = format!("cluster.nodes[{i}]");
            if !valid_id(&node.id) {
                self.error(&format!("{base}.id"), ID_RULE);
            } else if let Some(first) = seen.insert(&node.id, i) {
                self.error(
                    &format!("{base}.id"),
                    format!("id {:?} also appears in cluster.nodes[{first}]", node.id),
                );
            }
            if let Some(fp) = &node.fingerprint {
                let hex: String = fp.chars().filter(|c| *c != ':').collect();
                if hex.len() != 64 || !hex.chars().all(|c| c.is_ascii_hexdigit()) {
                    self.error(
                        &format!("{base}.fingerprint"),
                        "the SHA-256 of the certificate: 64 hex digits (pairs may be separated by :)",
                    );
                } else if !node.url.starts_with("https://") {
                    self.error(
                        &format!("{base}.fingerprint"),
                        "a certificate fingerprint needs an https:// url",
                    );
                }
            }
            if is_origin_like(&node.url) {
                let key = node.url.trim_end_matches('/').to_ascii_lowercase();
                if let Some(first) = urls.insert(key, i) {
                    self.error(
                        &format!("{base}.url"),
                        format!("same URL as cluster.nodes[{first}]"),
                    );
                }
            } else {
                self.error(
                    &format!("{base}.url"),
                    "must be an http:// or https:// URL with a host and optional port, and no path, query or user info",
                );
            }
            if let Some(play) = &node.play_url
                && !valid_play_url(play)
            {
                self.error(
                    &format!("{base}.play_url"),
                    "must be an http:// or https:// URL with a host and optional port and an optional path prefix, and no query, fragment or user info",
                );
            }
            if let Some(api) = &node.api_url
                && !(api.starts_with("http://") || api.starts_with("https://"))
            {
                self.error(
                    &format!("{base}.api_url"),
                    "must be an http:// or https:// URL",
                );
            }
            for (k, role) in node.roles.iter().enumerate() {
                if node.roles[..k].contains(role) {
                    self.error(
                        &format!("{base}.roles[{k}]"),
                        format!("role {} is listed twice", role.as_str()),
                    );
                }
            }
            if let Some(zone) = &node.zone
                && (zone.is_empty() || zone.len() > 64 || zone.chars().any(char::is_control))
            {
                self.error(
                    &format!("{base}.zone"),
                    "must be 1 to 64 characters of single-line text",
                );
            }
            if let Some(cpu) = node.capacity.cpu
                && (!cpu.is_finite() || cpu <= 0.0)
            {
                self.error(
                    &format!("{base}.capacity.cpu"),
                    "must be a positive number of cores",
                );
            }
            for (name, value) in [
                ("mbps_in", node.capacity.mbps_in),
                ("mbps_out", node.capacity.mbps_out),
                ("sessions", node.capacity.sessions),
                ("dvr_gb", node.capacity.dvr_gb),
            ] {
                if value == Some(0) {
                    self.error(
                        &format!("{base}.capacity.{name}"),
                        "must be at least 1 (leave it out for no limit)",
                    );
                }
            }
        }
        let controllers = cluster
            .nodes
            .iter()
            .filter(|n| n.has_role(ClusterRole::Controller))
            .count();
        match controllers {
            // A hot-standby pair has no controller (checked in `cluster_standby`).
            0 if cluster.is_standby() => {}
            0 => self.warn(
                "cluster.nodes",
                "no node has the controller role: placement and shared configuration need 1, 3 or 5 controllers",
            ),
            1 | 3 | 5 => {}
            2 | 4 => self.error(
                "cluster.nodes",
                format!(
                    "{controllers} nodes have the controller role: an even number cannot keep a majority after a partition; use {} or {}",
                    controllers - 1,
                    controllers + 1
                ),
            ),
            n => self.error(
                "cluster.nodes",
                format!("{n} nodes have the controller role: use 1, 3 or 5"),
            ),
        }
    }

    fn cluster_groups(&mut self, cluster: &Cluster) {
        let mut seen: HashMap<&str, usize> = HashMap::new();
        for (i, group) in cluster.groups.iter().enumerate() {
            let base = format!("cluster.groups[{i}]");
            if !valid_id(&group.id) {
                self.error(&format!("{base}.id"), ID_RULE);
            } else if let Some(first) = seen.insert(&group.id, i) {
                self.error(
                    &format!("{base}.id"),
                    format!("id {:?} also appears in cluster.groups[{first}]", group.id),
                );
            } else if cluster.node(&group.id).is_some() {
                self.error(
                    &format!("{base}.id"),
                    format!(
                        "{:?} is also the id of a node: a gammity input's from could not tell which one it names",
                        group.id
                    ),
                );
            }
            if group.nodes.is_empty() {
                self.error(&format!("{base}.nodes"), "must name at least one node");
            }
            for (k, member) in group.nodes.iter().enumerate() {
                let path = format!("{base}.nodes[{k}]");
                if group.nodes[..k].contains(member) {
                    self.error(&path, format!("node {member:?} is listed twice"));
                    continue;
                }
                let Some(node) = cluster.node(member) else {
                    let ids: Vec<&str> = cluster.nodes.iter().map(|n| n.id.as_str()).collect();
                    self.error(
                        &path,
                        super::unknown_reference(member, "a cluster node", "cluster.nodes", &ids),
                    );
                    continue;
                };
                for role in &group.roles {
                    if !node.has_role(*role) {
                        self.error(
                            &path,
                            format!(
                                "node {member:?} lacks the role {} that the group shares: add it to the node's roles",
                                role.as_str()
                            ),
                        );
                    }
                }
            }
            for (k, role) in group.roles.iter().enumerate() {
                if group.roles[..k].contains(role) {
                    self.error(
                        &format!("{base}.roles[{k}]"),
                        format!("role {} is listed twice", role.as_str()),
                    );
                }
            }
        }
    }

    /// `cluster.sync` and `cluster.groups[].sync` (task 15.3): every selector parses, a list
    /// names each part once, and no node gets the same part from two of its groups.
    fn cluster_sync(&mut self, cluster: &Cluster) {
        if let Some(spec) = &cluster.sync {
            for message in crate::shared::check_sync(spec) {
                self.error("cluster.sync", message);
            }
        }
        let mut broken = false;
        for (i, group) in cluster.groups.iter().enumerate() {
            let shares = group.sync.as_ref().is_some_and(|s| !s.share.is_empty());
            let has_candidate = group.nodes.iter().any(|n| {
                cluster
                    .node(n)
                    .is_some_and(|n| n.has_role(ClusterRole::Controller))
            });
            if shares && !has_candidate {
                self.warn(
                    &format!("cluster.groups[{i}].sync"),
                    "no member of the group is a controller candidate: the controller takes the parts a group shares from its own config, so these parts stay frozen until a candidate joins the group",
                );
            }
            if let Some(spec) = &group.sync {
                for message in crate::shared::check_sync(spec) {
                    broken = true;
                    self.error(&format!("cluster.groups[{i}].sync"), message);
                }
            }
        }
        if broken
            || cluster
                .sync
                .as_ref()
                .is_some_and(|s| !crate::shared::check_sync(s).is_empty())
        {
            return;
        }
        for node in &cluster.nodes {
            if let Err(conflicts) = crate::shared::inherited_pieces(cluster, &node.id) {
                for message in conflicts {
                    self.error("cluster.groups", message);
                }
            }
        }
        self.sync_own(cluster);
        for (j, node) in cluster.nodes.iter().enumerate() {
            self.node_sync(cluster, j, node);
        }
    }

    /// `cluster.sync.own` and `cluster.groups[].sync.own`: fields of shared streams every
    /// member keeps for itself, the controller as well.
    fn sync_own(&mut self, cluster: &Cluster) {
        let specs = std::iter::once(("cluster.sync".to_owned(), "*", cluster.sync.as_ref())).chain(
            cluster.groups.iter().enumerate().map(|(i, g)| {
                (
                    format!("cluster.groups[{i}].sync"),
                    g.id.as_str(),
                    g.sync.as_ref(),
                )
            }),
        );
        for (path, scope, spec) in specs {
            let Some(spec) = spec.filter(|s| !s.own.is_empty()) else {
                continue;
            };
            let shares_streams = crate::shared::all_pieces(cluster)
                .iter()
                .any(|p| p.scope == scope && p.section == "streams");
            if shares_streams {
                self.warn(
                    &format!("{path}.own"),
                    "the controller keeps these fields for itself as well: a change of them on the controller changes only the controller (a stream created there starts on every node with the controller's value)",
                );
            } else {
                self.warn(
                    &format!("{path}.own"),
                    "has no effect: this list shares no streams",
                );
            }
            for (k, part) in spec.own.iter().enumerate() {
                if spec.own[..k].contains(part) {
                    self.error(
                        &format!("{path}.own[{k}]"),
                        format!("{} is listed twice", part.as_str()),
                    );
                }
            }
        }
    }

    /// `cluster.nodes[j].sync` (the `sync` of a neighbor node): what one node takes of what
    /// its cluster and groups share (AD-N8). It can only take less: naming a part that is not
    /// shared with it has no effect, and a controller candidate that takes less cannot change
    /// what it does not take while it is the controller (AD-N9).
    fn node_sync(&mut self, cluster: &Cluster, j: usize, node: &crate::model::ClusterNode) {
        use crate::model::NodeSelection;
        use crate::shared::{Part, Selector};
        let Some(spec) = &node.sync else {
            return;
        };
        let base = format!("cluster.nodes[{j}].sync");
        let inherited = crate::shared::inherited_pieces(cluster, &node.id).unwrap_or_default();
        let has_entries = |section: &str| {
            inherited
                .iter()
                .any(|p| p.section == section && matches!(p.part, Part::Entries { .. }))
        };
        for (k, text) in spec.local.iter().enumerate() {
            let path = format!("{base}.local[{k}]");
            if spec.local[..k].contains(text) {
                self.error(&path, format!("\"{text}\" is listed twice"));
                continue;
            }
            let one = crate::model::NodeSync {
                local: vec![text.clone()],
                ..crate::model::NodeSync::default()
            };
            let selectors = match crate::shared::local_selectors(&one) {
                Ok(s) => s,
                Err(e) => {
                    for message in e {
                        self.error(&path, message);
                    }
                    continue;
                }
            };
            let shared = selectors.iter().any(|s| match s {
                Selector::Section(section) => inherited.iter().any(|p| p.section == *section),
                Selector::Part(section, key) => inherited.iter().any(|p| {
                    p.section == *section
                        && match &p.part {
                            Part::Key(k) => k == key,
                            Part::Whole { except } => !except.contains(key),
                            Part::Entries { .. } => false,
                        }
                }),
                Selector::Entries(..) | Selector::None(_) => false,
            });
            if !shared {
                self.warn(
                    &path,
                    format!(
                        "\"{text}\" is not shared with node {}: keeping it local has no effect",
                        node.id
                    ),
                );
            }
        }
        for (field, section, sel) in [
            ("streams", "streams", &spec.streams),
            ("multiplexes", "multiplexes", &spec.multiplexes),
            ("transcoders", "transcoders", &spec.transcoders),
        ] {
            let Some(sel) = sel else { continue };
            let path = format!("{base}.{field}");
            if section == "transcoders"
                && let NodeSelection::Selector(s) = sel
                && (!s.categories.is_empty() || !s.tags.is_empty())
            {
                self.error(&path, "transcoders are chosen by id (ids)");
            }
            if let NodeSelection::Selector(s) = sel
                && s.is_empty()
            {
                self.warn(
                    &path,
                    "an empty selection takes none of the shared entries; write \"none\" to say so",
                );
            }
            if !has_entries(section) {
                self.warn(
                    &path,
                    format!(
                        "no {section} are shared with node {}: the selection has no effect",
                        node.id
                    ),
                );
            }
        }
        if let Some(own) = &spec.own {
            for (k, part) in own.iter().enumerate() {
                if own[..k].contains(part) {
                    self.error(
                        &format!("{base}.own[{k}]"),
                        format!("{} is listed twice", part.as_str()),
                    );
                }
            }
            if !own.is_empty() && !has_entries("streams") {
                self.warn(
                    &format!("{base}.own"),
                    format!(
                        "no streams are shared with node {}: keeping fields of them has no effect",
                        node.id
                    ),
                );
            }
        }
        if node.has_role(ClusterRole::Controller) {
            let pieces = crate::shared::node_pieces(cluster, &node.id).unwrap_or_default();
            let narrows = pieces.iter().any(|p| p.narrow.is_some());
            let keeps = !spec.local.is_empty() || spec.own.as_ref().is_some_and(|o| !o.is_empty());
            let mut what = Vec::new();
            if narrows {
                what.push("does not take all shared channels");
            }
            if keeps {
                what.push("keeps shared parts for itself");
            }
            if !what.is_empty() {
                self.warn(
                    &base,
                    format!(
                        "controller candidate {} {}: while it is the controller it cannot change what it does not take, which keeps its last shared value; prefer controller candidates that take everything",
                        node.id,
                        what.join(" and ")
                    ),
                );
            }
        }
    }

    /// `cluster.standby` (AD-56, task 15.12): a pair of two nodes without controller and
    /// without placement, a peer that is the other node, witnesses that parse.
    fn cluster_standby(&mut self, c: &Config, cluster: &Cluster) {
        let Some(sb) = &cluster.standby else {
            return;
        };
        let base = "cluster.standby";
        if sb.peer == cluster.id {
            self.error(
                &format!("{base}.peer"),
                "names this node: the peer is the other node of the pair",
            );
        } else if cluster.node(&sb.peer).is_none() {
            let ids: Vec<&str> = cluster.nodes.iter().map(|n| n.id.as_str()).collect();
            self.error(
                &format!("{base}.peer"),
                super::unknown_reference(&sb.peer, "a cluster node", "cluster.nodes", &ids),
            );
        }
        if cluster.nodes.len() != 2 {
            self.error(
                "cluster.nodes",
                format!(
                    "a hot-standby pair has exactly two nodes (got {})",
                    cluster.nodes.len()
                ),
            );
        }
        for (i, node) in cluster.nodes.iter().enumerate() {
            if node.has_role(ClusterRole::Controller) {
                self.error(
                    &format!("cluster.nodes[{i}].roles"),
                    "a hot-standby pair has no controller: remove the controller role (a pair cannot keep a majority)",
                );
            }
        }
        if cluster.shares_config() {
            self.error(
                "cluster.sync",
                "a hot-standby pair has no controller to share configuration through: keep the two configs in step yourself (for example with the same file on both nodes)",
            );
        }
        for (i, stream) in c.streams.iter().enumerate() {
            if stream.placement.is_some() {
                self.error(
                    &format!("streams[{i}].placement"),
                    "a hot-standby pair runs every stream on both nodes: placement is for clusters with a controller",
                );
            }
        }
        for (i, t) in c.transcoders.iter().enumerate() {
            if t.placement.is_some() {
                self.error(
                    &format!("transcoders[{i}].placement"),
                    "a hot-standby pair runs every transcoder on both nodes: placement is for clusters with a controller",
                );
            }
        }
        self.range(
            &format!("{base}.priority"),
            sb.priority.into(),
            0,
            MAX_PLACEMENT_PRIORITY.into(),
        );
        self.range(
            &format!("{base}.dead_after_ms"),
            sb.dead_after_ms.into(),
            MIN_STANDBY_DEAD_AFTER_MS.into(),
            MAX_STANDBY_DEAD_AFTER_MS.into(),
        );
        self.range(
            &format!("{base}.preempt_delay_ms"),
            sb.preempt_delay_ms.into(),
            0,
            MAX_STANDBY_PREEMPT_DELAY_MS.into(),
        );
        if sb.witness.len() > MAX_STANDBY_WITNESSES {
            self.error(
                &format!("{base}.witness"),
                format!(
                    "at most {MAX_STANDBY_WITNESSES} witnesses (got {})",
                    sb.witness.len()
                ),
            );
        }
        for (i, w) in sb.witness.iter().enumerate() {
            let path = format!("{base}.witness[{i}]");
            if let Err(e) = WitnessTarget::parse(w) {
                self.error(&path, e);
            } else if sb.witness[..i].contains(w) {
                self.error(&path, format!("{w:?} is listed twice"));
            }
        }
        if sb.witness.is_empty() {
            self.warn(
                &format!("{base}.witness"),
                "no witnesses: a node that cannot hear its peer always becomes active, so a broken link between two healthy nodes gives two actives until it heals; add the gateway or another target on the path to the viewers",
            );
        } else if sb.witness.len() % 2 == 0 {
            self.warn(
                &format!("{base}.witness"),
                "an even number of witnesses: a majority needs more than half, so one more witness tolerates the same number of failures",
            );
        }
    }

    /// `outputs[].standby` has no effect without `cluster.standby`; a `udp` output with both
    /// `interface` and `source_address` gets a hint.
    fn output_standby(&mut self, c: &Config) {
        let pair = c.cluster.as_ref().is_some_and(Cluster::is_standby);
        let lists = c
            .streams
            .iter()
            .enumerate()
            .map(|(i, s)| (format!("streams[{i}]"), &s.outputs))
            .chain(
                c.multiplexes
                    .iter()
                    .enumerate()
                    .map(|(i, m)| (format!("multiplexes[{i}]"), &m.outputs)),
            );
        for (base, outputs) in lists {
            for (k, o) in outputs.iter().enumerate() {
                if !pair && o.standby_setting().is_some() {
                    self.warn(
                        &format!("{base}.outputs[{k}].standby"),
                        "has no effect without cluster.standby (a hot-standby pair)",
                    );
                }
                if let crate::model::Output::Udp(u) = o
                    && u.interface.is_some()
                    && u.source_address.is_some()
                {
                    self.warn(
                        &format!("{base}.outputs[{k}].source_address"),
                        "together with interface: the source address must be on that interface (or allowed by net.ipv4.ip_nonlocal_bind), and for multicast the interface decides where the packets leave",
                    );
                }
            }
        }
    }

    /// `streams[].cluster.nodes`: nodes of the cluster.
    fn stream_nodes(&mut self, c: &Config) {
        for (i, stream) in c.streams.iter().enumerate() {
            let Some(nodes) = stream.cluster.as_ref().map(|s| &s.nodes) else {
                continue;
            };
            if nodes.is_empty() {
                continue;
            }
            let path = format!("streams[{i}].cluster.nodes");
            let Some(cluster) = &c.cluster else {
                self.warn(&path, "has no effect without a cluster section");
                continue;
            };
            let ids: Vec<&str> = cluster.nodes.iter().map(|n| n.id.as_str()).collect();
            for (k, node) in nodes.iter().enumerate() {
                if nodes[..k].contains(node) {
                    self.error(
                        &format!("{path}[{k}]"),
                        format!("node {node:?} is listed twice"),
                    );
                } else if cluster.node(node).is_none() {
                    self.error(
                        &format!("{path}[{k}]"),
                        super::unknown_reference(node, "a cluster node", "cluster.nodes", &ids),
                    );
                }
            }
        }
        self.mux_nodes(c);
    }

    /// `multiplexes[].cluster.nodes` and `multiplexes[].placement`: in a cluster a
    /// multiplex with a push output (`udp`, an `srt` caller) or a Simulcrypt-scrambled
    /// service needs a `placement` or exactly one node in `cluster.nodes`, or every node
    /// would send (or scramble) it; the two keys are exclusive.
    fn mux_nodes(&mut self, c: &Config) {
        for (i, m) in c.multiplexes.iter().enumerate() {
            let path = format!("multiplexes[{i}].cluster.nodes");
            let nodes: &[String] = m.cluster.as_ref().map_or(&[], |s| s.nodes.as_slice());
            let Some(cluster) = &c.cluster else {
                if !nodes.is_empty() {
                    self.warn(&path, "has no effect without a cluster section");
                }
                if m.placement.is_some() {
                    self.warn(
                        &format!("multiplexes[{i}].placement"),
                        "has no effect without a cluster section",
                    );
                }
                continue;
            };
            if m.placement.is_some() && !nodes.is_empty() {
                self.error(
                    &path,
                    "cannot be combined with placement: the scheduler picks the node from placement.group (name one node in the group to pin it there)",
                );
            }
            // A hot-standby pair sends push outputs (and scrambles) only on its active node
            // (AD-56).
            let exclusive =
                m.enabled && !cluster.is_standby() && crate::effective::mux_is_exclusive(m);
            if exclusive && m.placement.is_none() && nodes.len() != 1 {
                self.error(
                    &path,
                    "in a cluster a multiplex with a push output (udp, an srt caller) or a Simulcrypt-scrambled service needs a placement (a group the scheduler picks one node from) or exactly one node here, or every node would send it",
                );
            } else if nodes.len() > 1 {
                self.error(
                    &path,
                    "names at most one node: give the multiplex a placement to let the scheduler choose among several",
                );
            }
            for (k, node) in nodes.iter().enumerate() {
                if cluster.node(node).is_none() {
                    let ids: Vec<&str> = cluster.nodes.iter().map(|n| n.id.as_str()).collect();
                    self.error(
                        &format!("{path}[{k}]"),
                        super::unknown_reference(node, "a cluster node", "cluster.nodes", &ids),
                    );
                }
            }
            let Some(p) = &m.placement else {
                continue;
            };
            let base = format!("multiplexes[{i}].placement");
            if cluster.is_standby() {
                self.error(
                    &base,
                    "a hot-standby pair runs every multiplex on both nodes (sending on the active one): placement is for clusters with a controller",
                );
                continue;
            }
            let members = self.placement_group(
                cluster,
                &format!("{base}.group"),
                &p.group,
                ClusterRole::Ingest,
            );
            self.range(
                &format!("{base}.priority"),
                p.priority.into(),
                0,
                MAX_PLACEMENT_PRIORITY.into(),
            );
            for (k, a) in p.adapters.iter().enumerate() {
                if a.is_empty() {
                    self.error(&format!("{base}.adapters[{k}]"), "must not be empty");
                } else if p.adapters[..k].contains(a) {
                    self.error(
                        &format!("{base}.adapters[{k}]"),
                        format!("adapter {a:?} is listed twice"),
                    );
                }
            }
            if let Some(zone) = &p.zone {
                self.placement_zone(cluster, &format!("{base}.zone"), zone, &members);
            }
        }
    }

    /// `streams[].placement` and `transcoders[].placement` (AD-48, task 15.6): every group
    /// exists and shares the role of its stage, DVR replicas fit the group, a zone names a
    /// zone of a member.
    fn placements(&mut self, c: &Config) {
        // `outputs[].stage` (task 15.7) only means something for a placed stream.
        for (i, stream) in c.streams.iter().enumerate() {
            if crate::effective::is_placed(c, stream) {
                continue;
            }
            // An unplaced stream runs on every node that has it (shared config: all of them),
            // so its push outputs would send from each, unless `cluster.nodes` names one.
            let one_node = stream
                .cluster
                .as_ref()
                .is_some_and(|sc| sc.nodes.len() == 1);
            // A hot-standby pair sends push outputs only on its active node (AD-56).
            let standby = c.cluster.as_ref().is_some_and(Cluster::is_standby);
            if c.cluster.is_some()
                && !standby
                && stream.enabled
                && !one_node
                && let Some((k, o)) = stream
                    .outputs
                    .iter()
                    .enumerate()
                    .find(|(_, o)| o.enabled() && o.is_push())
            {
                self.warn(
                        &format!("streams[{i}].outputs[{k}]"),
                        format!(
                            "the push output {:?} ({}) of a stream without placement is sent by every node that runs the stream: give the stream a placement, or limit it to one node with cluster.nodes",
                            o.id(),
                            o.kind()
                        ),
                    );
            }
            for (k, o) in stream.outputs.iter().enumerate() {
                if o.stage_setting().is_some() {
                    self.warn(
                        &format!("streams[{i}].outputs[{k}].stage"),
                        "has no effect: the stream is not placed by a cluster (no placement)",
                    );
                }
            }
        }
        for (i, stream) in c.streams.iter().enumerate() {
            let Some(p) = &stream.placement else {
                continue;
            };
            let base = format!("streams[{i}].placement");
            let Some(cluster) = &c.cluster else {
                self.warn(&base, "has no effect without a cluster section");
                continue;
            };
            let ingest = self.placement_group(
                cluster,
                &format!("{base}.ingest"),
                &p.ingest,
                ClusterRole::Ingest,
            );
            for (k, group) in p.deliver.iter().enumerate() {
                let path = format!("{base}.deliver[{k}]");
                if p.deliver[..k].contains(group) {
                    self.error(&path, format!("group {group:?} is listed twice"));
                } else {
                    self.placement_group(cluster, &path, group, ClusterRole::Deliver);
                }
            }
            let mut members: Vec<&str> = ingest.clone();
            if let Some(dvr) = &p.dvr {
                let group = self.placement_group(
                    cluster,
                    &format!("{base}.dvr.group"),
                    &dvr.group,
                    ClusterRole::Dvr,
                );
                self.range(
                    &format!("{base}.dvr.replicas"),
                    dvr.replicas.into(),
                    1,
                    MAX_DVR_REPLICAS.into(),
                );
                if !group.is_empty() && dvr.replicas as usize > group.len() {
                    self.error(
                        &format!("{base}.dvr.replicas"),
                        format!(
                            "{} replicas need as many nodes, but group {:?} has {}: each replica records on another node",
                            dvr.replicas,
                            dvr.group,
                            group.len()
                        ),
                    );
                }
                members.extend(group);
            }
            self.range(
                &format!("{base}.priority"),
                p.priority.into(),
                0,
                MAX_PLACEMENT_PRIORITY.into(),
            );
            if let Some(b) = p.bitrate_mbps
                && !(b.is_finite() && b > 0.0 && b <= 10_000.0)
            {
                self.error(
                    &format!("{base}.bitrate_mbps"),
                    "must be above 0 and at most 10000",
                );
            }
            if let Some(zone) = &p.zone {
                self.placement_zone(cluster, &format!("{base}.zone"), zone, &members);
            }
        }
        for (i, tc) in c.transcoders.iter().enumerate() {
            let Some(p) = &tc.placement else {
                continue;
            };
            let base = format!("transcoders[{i}].placement");
            let Some(cluster) = &c.cluster else {
                self.warn(&base, "has no effect without a cluster section");
                continue;
            };
            let members = self.placement_group(
                cluster,
                &format!("{base}.group"),
                &p.group,
                ClusterRole::Transcode,
            );
            self.range(
                &format!("{base}.priority"),
                p.priority.into(),
                0,
                MAX_PLACEMENT_PRIORITY.into(),
            );
            if let Some(cpu) = p.cpu
                && !(cpu.is_finite() && (0.0..=1024.0).contains(&cpu))
            {
                self.error(&format!("{base}.cpu"), "must be between 0 and 1024");
            }
            if let Some(zone) = &p.zone {
                self.placement_zone(cluster, &format!("{base}.zone"), zone, &members);
            }
        }
    }

    /// Checks that `group` exists and shares `role`; returns its members (empty when it
    /// does not exist).
    fn placement_group<'c>(
        &mut self,
        cluster: &'c Cluster,
        path: &str,
        group: &str,
        role: ClusterRole,
    ) -> Vec<&'c str> {
        let Some(g) = cluster.groups.iter().find(|g| g.id == group) else {
            let ids: Vec<&str> = cluster.groups.iter().map(|g| g.id.as_str()).collect();
            self.error(
                path,
                super::unknown_reference(group, "a cluster group", "cluster.groups", &ids),
            );
            return Vec::new();
        };
        if !g.roles.contains(&role) {
            self.error(
                path,
                format!(
                    "group {group:?} does not share the role {}: add it to the group's roles (every member must hold it)",
                    role.as_str()
                ),
            );
        }
        g.nodes.iter().map(String::as_str).collect()
    }

    /// Checks that some node of `members` is in `zone`.
    fn placement_zone(&mut self, cluster: &Cluster, path: &str, zone: &str, members: &[&str]) {
        if members.is_empty() {
            return;
        }
        let found = members
            .iter()
            .filter_map(|m| cluster.node(m))
            .any(|n| n.zone.as_deref() == Some(zone));
        if !found {
            self.error(
                path,
                format!("no node of the placement's groups is in zone {zone:?}: the jobs could never be placed"),
            );
        }
    }

    /// `cluster.transport`, `srt_latency_ms` and `transport_rules` (task 15.13): the selectors
    /// name nodes, groups or zones that exist, the latencies are in range, and this node has
    /// the SRT listener when one of its own hops runs over SRT. Whether the other nodes have
    /// theirs cannot be seen from here: a pull from one that has not fails with a clear
    /// reason in `GET /api/v1/link`.
    fn transport_rules(&mut self, c: &Config, cluster: &Cluster) {
        if cluster.transport_rules.len() > MAX_TRANSPORT_RULES {
            self.error(
                "cluster.transport_rules",
                format!("at most {MAX_TRANSPORT_RULES} rules"),
            );
        }
        let zones: Vec<&str> = cluster
            .nodes
            .iter()
            .filter_map(|n| n.zone.as_deref())
            .collect();
        for (i, rule) in cluster.transport_rules.iter().enumerate() {
            let base = format!("cluster.transport_rules[{i}]");
            for (side, selectors) in [("a", &rule.a), ("b", &rule.b)] {
                if selectors.is_empty() {
                    self.error(&format!("{base}.{side}"), "must name at least one selector");
                }
                for (k, selector) in selectors.iter().enumerate() {
                    let path = format!("{base}.{side}[{k}]");
                    if selectors[..k].contains(selector) {
                        self.error(&path, format!("{selector:?} is listed twice"));
                    } else if let Some(zone) = selector.strip_prefix(ZONE_SELECTOR) {
                        if !zones.contains(&zone) {
                            let mut known = zones.clone();
                            known.sort_unstable();
                            known.dedup();
                            self.error(
                                &path,
                                super::unknown_reference(
                                    zone,
                                    "a zone of a cluster node",
                                    "cluster.nodes[].zone",
                                    &known,
                                ),
                            );
                        }
                    } else if cluster.node(selector).is_none()
                        && !cluster.groups.iter().any(|g| g.id == *selector)
                    {
                        let ids: Vec<&str> = cluster
                            .nodes
                            .iter()
                            .map(|n| n.id.as_str())
                            .chain(cluster.groups.iter().map(|g| g.id.as_str()))
                            .collect();
                        self.error(
                            &path,
                            super::unknown_reference(
                                selector,
                                "a cluster node or group (or zone:<name>)",
                                "cluster.nodes or cluster.groups",
                                &ids,
                            ),
                        );
                    }
                }
            }
            if let Some(ms) = rule.latency_ms {
                if rule.transport == ClusterTransport::Http {
                    self.error(
                        &format!("{base}.latency_ms"),
                        "only for the srt transport: remove it or set transport to srt",
                    );
                }
                self.range(&format!("{base}.latency_ms"), ms.into(), 20, 10_000);
            }
            let covers_a_pair = rule.a.iter().any(|x| {
                cluster.selector_nodes(x).into_iter().any(|nx| {
                    rule.b
                        .iter()
                        .any(|y| cluster.selector_nodes(y).iter().any(|ny| *ny != nx))
                })
            });
            if !covers_a_pair && !rule.a.is_empty() && !rule.b.is_empty() {
                self.warn(
                    &base,
                    "covers no pair of different nodes: the rule has no effect",
                );
            }
        }
        if let Some(ms) = cluster.srt_latency_ms {
            self.range("cluster.srt_latency_ms", ms.into(), 20, 10_000);
        }
        let own = &cluster.id;
        let srt_hop = cluster
            .nodes
            .iter()
            .filter(|n| n.id != *own)
            .map(|n| cluster.hop(own, &n.id))
            .find(|h| h.transport == ClusterTransport::Srt);
        match srt_hop {
            Some(hop) if c.link.srt_mode() == crate::model::LinkSrt::Off => {
                self.error(
                    &hop.source.describe(),
                    "this node has hops over SRT but the SRT of the link is off (link.srt off, or link.srt_port 0): set link.srt to auto or outputs",
                );
            }
            None if cluster.srt_latency_ms.is_some() => {
                self.warn(
                    "cluster.srt_latency_ms",
                    "no hop of this node uses SRT: the latency has no effect",
                );
            }
            _ => {}
        }
    }

    /// `cluster.dvr_fallback` (task 15.11) and the `fallback` of the nodes' DVR policies
    /// (AD-N16): `proxy` relays clear segments, which a stream with `dvr.encryption` never
    /// answers from another node; `redirect` needs a `play_url`. While neither is written an
    /// encrypted archive is redirected, which needs a `play_url` as well.
    fn dvr_fallback(&mut self, c: &Config, cluster: &Cluster) {
        let any_play_url = cluster.nodes.iter().any(|n| n.play_url.is_some());
        let has_dvr = c.streams.iter().any(|s| s.dvr.is_some());
        let encrypted: Vec<usize> = c
            .streams
            .iter()
            .enumerate()
            .filter(|(_, s)| s.dvr.as_ref().is_some_and(|d| d.encryption.is_some()))
            .map(|(i, _)| i)
            .collect();
        let mut written: Vec<(String, DvrFallback)> = Vec::new();
        if let Some(mode) = cluster.dvr_fallback {
            written.push(("cluster.dvr_fallback".to_owned(), mode));
        }
        for (j, n) in cluster.nodes.iter().enumerate() {
            if let Some(mode) = n.dvr.as_ref().and_then(|d| d.fallback) {
                written.push((format!("cluster.nodes[{j}].dvr.fallback"), mode));
            }
        }
        for (path, mode) in &written {
            match mode {
                DvrFallback::Proxy => {
                    for i in &encrypted {
                        self.warn(
                            &format!("streams[{i}].dvr.encryption"),
                            format!(
                                "{path} is proxy: ranges recorded on another node are not relayed for an encrypted archive (the relay is clear); use redirect"
                            ),
                        );
                    }
                }
                DvrFallback::Redirect => {
                    if !any_play_url && has_dvr {
                        self.warn(
                            path,
                            "redirect needs the play_url of the nodes that record: without one, catch-up of a range recorded elsewhere answers 404",
                        );
                    }
                }
                DvrFallback::Off => {}
            }
        }
        let some_node_unwritten = cluster.dvr_fallback.is_none()
            && cluster
                .nodes
                .iter()
                .any(|n| n.dvr.as_ref().and_then(|d| d.fallback).is_none());
        if some_node_unwritten && !any_play_url {
            for i in &encrypted {
                self.warn(
                    &format!("streams[{i}].dvr.encryption"),
                    "cluster.dvr_fallback is left out, so catch-up of an encrypted archive recorded on another node is redirected (the relay is clear), but no node has a play_url: such a request answers 404; give the recording nodes a play_url",
                );
            }
        }
    }

    /// The DVR policies of the nodes (`cluster.nodes[].dvr`, AD-N11): their own values, DVR
    /// replicas that more nodes must record than the policies allow, and streams with `dvr`
    /// that no node records.
    fn node_dvr(&mut self, c: &Config, cluster: &Cluster) {
        use crate::model::NodeRecord;
        use crate::nodes::policy::records;
        for (j, n) in cluster.nodes.iter().enumerate() {
            let Some(policy) = &n.dvr else { continue };
            let base = format!("cluster.nodes[{j}].dvr");
            if let Some(NodeRecord::Selector(sel)) = &policy.record
                && sel.is_empty()
            {
                self.warn(
                    &format!("{base}.record"),
                    "an empty selection records no channel; write \"none\" to say so",
                );
            }
            if policy.retention_h == Some(0) {
                self.error(&format!("{base}.retention_h"), "must be at least 1");
            }
        }
        if !cluster
            .nodes
            .iter()
            .any(|n| n.dvr.as_ref().is_some_and(|d| d.record.is_some()))
        {
            return;
        }
        let members = |group: &str| -> Vec<&str> {
            let mut out: Vec<&str> = cluster
                .groups
                .iter()
                .filter(|g| g.id == group)
                .flat_map(|g| g.nodes.iter().map(String::as_str))
                .collect();
            out.sort_unstable();
            out.dedup();
            out
        };
        for (i, s) in c.streams.iter().enumerate() {
            let Some(dvr) = s.dvr.as_ref().filter(|d| d.enabled) else {
                continue;
            };
            if dvr.mirrors() {
                continue;
            }
            let placed_dvr = s.placement.as_ref().and_then(|p| p.dvr.as_ref());
            let candidates: Vec<&str> = if let Some(d) = placed_dvr {
                members(&d.group)
            } else if let Some(p) = &s.placement {
                // Recorded where it is ingested.
                members(&p.ingest)
            } else if let Some(nodes) = s
                .cluster
                .as_ref()
                .map(|k| &k.nodes)
                .filter(|n| !n.is_empty())
            {
                nodes.iter().map(String::as_str).collect()
            } else {
                cluster.nodes.iter().map(|n| n.id.as_str()).collect()
            };
            let recording = candidates.iter().filter(|n| records(c, n, &s.id)).count();
            if let Some(d) = placed_dvr
                && recording > 0
                && u32::try_from(recording).unwrap_or(u32::MAX) < d.replicas
            {
                self.warn(
                    &format!("streams[{i}].placement.dvr.replicas"),
                    format!(
                        "{} replicas, but only {recording} member(s) of group \"{}\" record this stream by their dvr.record policy: the other replicas stay pending",
                        d.replicas, d.group
                    ),
                );
            }
            if recording == 0 && !candidates.is_empty() {
                self.warn(
                    &format!("streams[{i}].dvr"),
                    "no node that could record this stream does by its dvr.record policy: nothing of it is recorded in the cluster",
                );
            }
        }
    }

    /// `cluster.balancer` (task 15.9, AD-52): the load mark, the client zones, and the nodes the
    /// balancer redirects to (they need a `play_url`; the zones need nodes that carry them).
    fn balancer(&mut self, c: &Config, cluster: &Cluster) {
        let settings = &cluster.balancer;
        if !(0.05..=1.0).contains(&settings.max_load) {
            self.error(
                "cluster.balancer.max_load",
                "must be between 0.05 and 1 (a share of the scarcest resource of a node)",
            );
        }
        if settings.zones.len() > MAX_BALANCER_ZONES {
            self.error(
                "cluster.balancer.zones",
                format!("at most {MAX_BALANCER_ZONES} entries"),
            );
        }
        for (i, z) in settings.zones.iter().enumerate() {
            let path = format!("cluster.balancer.zones[{i}]");
            if z.zone.trim().is_empty() {
                self.error(&format!("{path}.zone"), "must not be empty");
            } else if !cluster
                .nodes
                .iter()
                .any(|n| n.zone.as_deref() == Some(z.zone.as_str()))
            {
                self.warn(
                    &format!("{path}.zone"),
                    format!(
                        "no node has the zone {:?} (cluster.nodes[].zone): clients of this network are not tied to a zone",
                        z.zone
                    ),
                );
            }
        }
        let balancers = cluster
            .nodes
            .iter()
            .any(|n| n.has_role(ClusterRole::Balancer));
        self.balancer_redirect(c, balancers);
        // On a balancer node `/lb/` belongs to the balancer: a play path below it is never served.
        if cluster
            .own()
            .is_some_and(|n| n.has_role(ClusterRole::Balancer))
        {
            for (i, s) in c.streams.iter().enumerate() {
                for (j, o) in s.outputs.iter().enumerate() {
                    if o.http_path(&s.id)
                        .is_some_and(|p| p == "/lb" || p.starts_with("/lb/"))
                    {
                        self.warn(
                            &format!("streams[{i}].outputs[{j}].path"),
                            "this node has the balancer role: /lb/ is answered by the balancer, so this output is not reachable on it; use another path",
                        );
                    }
                }
            }
        }
        if balancers {
            for (i, n) in cluster.nodes.iter().enumerate() {
                if n.has_role(ClusterRole::Deliver) && n.play_url.is_none() {
                    self.warn(
                        &format!("cluster.nodes[{i}].play_url"),
                        "the balancer redirects viewers only to nodes with a play_url: this node is chosen only for requests that reach it directly",
                    );
                }
            }
            if !cluster
                .nodes
                .iter()
                .any(|n| n.has_role(ClusterRole::Deliver))
            {
                self.warn(
                    "cluster.nodes",
                    "a node has the balancer role but no node has the deliver role: /lb/ has nowhere to send viewers",
                );
            }
        } else if (crate::model::BalancerSettings {
            redirect: None,
            ..settings.clone()
        }) != crate::model::BalancerSettings::default()
        {
            self.warn(
                "cluster.balancer",
                "no node has the balancer role: the settings have no effect",
            );
        }
    }

    fn cluster_transport(&mut self, c: &Config, cluster: &Cluster) {
        if let Some(tls) = &cluster.tls {
            for (name, value) in [("ca", &tls.ca), ("cert", &tls.cert), ("key", &tls.key)] {
                if value.trim().is_empty() {
                    self.error(&format!("cluster.tls.{name}"), "must not be empty");
                }
            }
            for (i, node) in cluster.nodes.iter().enumerate() {
                if node.url.starts_with("http://") {
                    self.error(
                        &format!("cluster.nodes[{i}].url"),
                        "cluster.tls is set: node URLs must be https://",
                    );
                }
            }
            for (i, l) in c.http.listeners.iter().enumerate() {
                if !l.roles.contains(&ListenerRole::Cluster) {
                    continue;
                }
                if l.roles.len() > 1 {
                    self.error(
                        &format!("http.listeners[{i}].roles"),
                        "with cluster.tls a listener with the cluster role serves only that role (it demands client certificates)",
                    );
                }
                if l.tls.is_some() {
                    self.error(
                        &format!("http.listeners[{i}].tls"),
                        "with cluster.tls the cluster listener uses the certificate of cluster.tls: remove this one",
                    );
                }
            }
        } else if !cluster.allow_plaintext {
            for (i, node) in cluster.nodes.iter().enumerate() {
                if node.url.starts_with("http://") {
                    self.error(
                        &format!("cluster.nodes[{i}].url"),
                        "plain http:// between nodes needs cluster.allow_plaintext: true (private networks only) or cluster.tls",
                    );
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use crate::{Issue, load_str};

    const SECRET: &str = "0123456789abcdef0123456789abcdef";

    fn issues(cluster: &str, listeners: &str) -> Vec<Issue> {
        let text = format!(
            r#"{{ "version": 1, "http": {{ "listeners": {listeners} }}, "cluster": {cluster} }}"#
        );
        let value: serde_json::Value = serde_json::from_str(&text).expect("json");
        let config: crate::Config = serde_json::from_value(value).expect("model");
        crate::validate(&config)
    }

    const LISTENERS: &str = r#"[ { "bind": "127.0.0.1:18000" },
        { "bind": "127.0.0.1:18001", "roles": ["cluster"] } ]"#;

    fn three(extra: &str) -> String {
        format!(
            r#"{{ "id": "a", "secret": "{SECRET}", "allow_plaintext": true, {extra}
                "nodes": [
                  {{ "id": "a", "url": "http://127.0.0.1:18001", "roles": ["controller", "ingest"] }},
                  {{ "id": "b", "url": "http://127.0.0.1:18011", "roles": ["controller"] }},
                  {{ "id": "c", "url": "http://127.0.0.1:18021", "roles": ["controller", "deliver"] }}
                ] }}"#
        )
    }

    fn errors(list: &[Issue]) -> Vec<String> {
        list.iter()
            .filter(|i| i.is_error())
            .map(ToString::to_string)
            .collect()
    }

    fn placed(cluster_extra: &str, streams: &str, transcoders: &str) -> Vec<Issue> {
        let text = format!(
            r#"{{ "version": 1, "http": {{ "listeners": {LISTENERS} }},
                "streams": {streams}, "transcoders": {transcoders},
                "cluster": {} }}"#,
            three(cluster_extra)
        );
        let config: crate::Config = serde_json::from_str(&text).expect("model");
        crate::validate(&config)
    }

    const GROUPS: &str = r#""groups": [
          { "id": "in", "nodes": ["a"], "roles": ["ingest"] },
          { "id": "edge", "nodes": ["c"], "roles": ["deliver"] },
          { "id": "all", "nodes": ["a", "b", "c"] } ],"#;

    fn placed_stream(placement: &str) -> String {
        format!(
            r#"[ {{ "id": "s1", "inputs": [ {{ "id": "i", "type": "udp", "address": "239.255.0.1" }} ],
                  "placement": {placement} }} ]"#
        )
    }

    #[test]
    fn placements_name_groups_that_share_the_stage_role() {
        let ok = placed(
            GROUPS,
            &placed_stream(r#"{ "ingest": "in", "deliver": ["edge"], "priority": 5 }"#),
            "[]",
        );
        assert!(errors(&ok).is_empty(), "{ok:?}");
        let bad = placed(
            GROUPS,
            &placed_stream(
                r#"{ "ingest": "edge", "deliver": ["edge", "edge", "nope"], "priority": 2000,
                     "dvr": { "group": "all", "replicas": 4 }, "zone": "mars", "bitrate_mbps": 0 }"#,
            ),
            "[]",
        );
        let e = errors(&bad).join("\n");
        assert!(
            e.contains("streams[0].placement.ingest") && e.contains("role ingest"),
            "{e}"
        );
        assert!(
            e.contains("streams[0].placement.deliver[1]") && e.contains("twice"),
            "{e}"
        );
        assert!(e.contains("streams[0].placement.deliver[2]"), "{e}");
        assert!(
            e.contains("streams[0].placement.dvr.group") && e.contains("role dvr"),
            "{e}"
        );
        assert!(
            e.contains("streams[0].placement.dvr.replicas") && e.contains("has 3"),
            "{e}"
        );
        assert!(e.contains("streams[0].placement.priority"), "{e}");
        assert!(e.contains("streams[0].placement.zone"), "{e}");
        assert!(e.contains("streams[0].placement.bitrate_mbps"), "{e}");
    }

    fn synced(from: &str) -> Vec<Issue> {
        let stream = format!(
            r#"[ {{ "id": "s1", "inputs": [ {{ "id": "i", "type": "udp", "address": "239.255.0.1" }} ],
                  "dvr": {{ "retention_h": 24, "sync": {{ "mode": "mirror", "from": {from} }} }} }} ]"#
        );
        placed(GROUPS, &stream, "[]")
    }

    #[test]
    fn dvr_sync_names_nodes_and_groups_of_the_cluster() {
        // Nodes and groups are providers of an archive copy (task 15.10).
        let ok = synced(r#"["b", "all"]"#);
        assert!(errors(&ok).is_empty(), "{ok:?}");
        // Not this node, and not a name that exists nowhere.
        let e = errors(&synced(r#"["a", "nope"]"#)).join("\n");
        assert!(
            e.contains("dvr.sync.from[0]") && e.contains("this node"),
            "{e}"
        );
        assert!(
            e.contains("dvr.sync.from[1]") && e.contains("cluster.groups"),
            "{e}"
        );
    }

    #[test]
    fn play_urls_are_a_base_with_an_optional_path_prefix() {
        use super::super::cluster::valid_play_url;
        for ok in [
            "http://n1:8000",
            "https://tv.example.net/",
            "https://tv.example.net/edge/a",
            "http://127.0.0.1:8000",
        ] {
            assert!(valid_play_url(ok), "{ok}");
        }
        for bad in [
            "ftp://n1",
            "n1:8000",
            "https://",
            "https://u:p@n1",
            "https://n1?x=1",
            "https://n1/a?x=1",
            "https://n1/a#f",
            "https://n1/../x",
            "https://n1/a b",
            "https://:8000",
        ] {
            assert!(!valid_play_url(bad), "{bad}");
        }
    }

    #[test]
    fn dvr_fallback_defaults_to_proxy_and_warns_where_it_cannot_work() {
        let dvr = r#"[ { "id": "s1", "inputs": [ { "id": "i", "type": "udp", "address": "239.255.0.1" } ],
                         "dvr": { "retention_h": 24 } } ]"#;
        let enc = r#"[ { "id": "s1", "inputs": [ { "id": "i", "type": "udp", "address": "239.255.0.1" } ],
                         "dvr": { "retention_h": 24, "encryption": { "method": "aes-128" } } } ]"#;
        let warnings = |list: &[Issue]| -> Vec<String> {
            list.iter()
                .filter(|i| !i.is_error())
                .map(ToString::to_string)
                .collect()
        };
        let config: crate::Config =
            serde_json::from_str(&format!(r#"{{ "version": 1, "cluster": {} }}"#, three("")))
                .unwrap();
        // Left out: nothing is written, the default is proxy (AD-N16).
        assert_eq!(config.cluster.as_ref().unwrap().dvr_fallback, None);
        assert_eq!(
            crate::nodes::policy::fallback_for(&config, "a", false),
            crate::model::DvrFallback::Proxy
        );
        // Left out, an encrypted archive is redirected; without any play_url that is a 404.
        assert_eq!(
            crate::nodes::policy::fallback_for(&config, "a", true),
            crate::model::DvrFallback::Redirect
        );
        assert!(
            warnings(&placed("", dvr, "[]"))
                .iter()
                .all(|w| !w.contains("dvr_fallback") && !w.contains("play_url"))
        );
        let w = warnings(&placed("", enc, "[]")).join("\n");
        assert!(
            w.contains("streams[0].dvr.encryption")
                && w.contains("left out")
                && w.contains("play_url"),
            "{w}"
        );
        // A written redirect without a play_url on any node: a warning on the setting.
        let redirect = r#""dvr_fallback": "redirect","#;
        let w = warnings(&placed(redirect, dvr, "[]")).join("\n");
        assert!(
            w.contains("cluster.dvr_fallback") && w.contains("play_url"),
            "{w}"
        );
        // A stream without archive has nothing to redirect.
        let none = r#"[ { "id": "s1", "inputs": [ { "id": "i", "type": "udp", "address": "239.255.0.1" } ] } ]"#;
        assert!(
            !warnings(&placed(redirect, none, "[]"))
                .join("\n")
                .contains("dvr_fallback")
        );
        // A written proxy needs no play_url but cannot relay an encrypted archive; off warns
        // about nothing.
        let proxy = r#""dvr_fallback": "proxy","#;
        assert!(
            !warnings(&placed(proxy, dvr, "[]"))
                .join("\n")
                .contains("dvr_fallback")
        );
        let w = warnings(&placed(proxy, enc, "[]")).join("\n");
        assert!(
            w.contains("streams[0].dvr.encryption") && w.contains("use redirect"),
            "{w}"
        );
        let off = r#""dvr_fallback": "off","#;
        assert!(
            warnings(&placed(off, enc, "[]"))
                .iter()
                .all(|w| !w.contains("dvr_fallback") && !w.contains("play_url"))
        );
        // An unknown value is refused when the file is read.
        assert!(
            serde_json::from_str::<crate::Config>(&format!(
                r#"{{ "version": 1, "cluster": {} }}"#,
                three(r#""dvr_fallback": "bounce","#)
            ))
            .is_err()
        );
    }

    /// A cluster of `a`, `b` and `c` (all in group `rec`, role `dvr`) with the DVR policy
    /// `policy_b` on `b` and `policy_c` on `c`, and `streams`.
    fn with_node_dvr(policy_b: &str, policy_c: &str, streams: &str) -> Vec<Issue> {
        let text = format!(
            r#"{{ "version": 1, "http": {{ "listeners": {LISTENERS} }}, "streams": {streams},
                "cluster": {{ "id": "a", "secret": "{SECRET}", "allow_plaintext": true,
                  "groups": [ {{ "id": "rec", "nodes": ["a", "b", "c"], "roles": ["dvr", "ingest"] }} ],
                  "nodes": [
                    {{ "id": "a", "url": "http://127.0.0.1:18001", "roles": ["controller", "dvr", "ingest"] }},
                    {{ "id": "b", "url": "http://127.0.0.1:18011", "roles": ["controller", "dvr", "ingest"],
                       "dvr": {policy_b} }},
                    {{ "id": "c", "url": "http://127.0.0.1:18021", "roles": ["controller", "dvr", "ingest"],
                       "dvr": {policy_c} }}
                  ] }} }}"#
        );
        let config: crate::Config = serde_json::from_str(&text).expect("model");
        crate::validate(&config)
    }

    #[test]
    fn node_dvr_policies_warn_where_they_cannot_work() {
        let warnings = |list: &[Issue]| -> String {
            list.iter()
                .filter(|i| !i.is_error())
                .map(ToString::to_string)
                .collect::<Vec<_>>()
                .join("\n")
        };
        let tagged = r#"[ { "id": "s1", "tags": ["important"],
                "inputs": [ { "id": "i", "type": "udp", "address": "239.255.0.1" } ],
                "dvr": { "retention_h": 24 },
                "placement": { "ingest": "rec", "dvr": { "group": "rec", "replicas": 3 } } } ]"#;
        let plain = r#"[ { "id": "s1",
                "inputs": [ { "id": "i", "type": "udp", "address": "239.255.0.1" } ],
                "dvr": { "retention_h": 24 },
                "placement": { "ingest": "rec", "dvr": { "group": "rec", "replicas": 2 } } } ]"#;
        let enc = r#"[ { "id": "s1",
                "inputs": [ { "id": "i", "type": "udp", "address": "239.255.0.1" } ],
                "dvr": { "retention_h": 24, "encryption": { "method": "aes-128" } } } ]"#;
        // Every member records a tagged stream: no warning.
        let only_tagged = r#"{ "record": { "tags": ["important"] }, "retention_h": 120 }"#;
        let ok = with_node_dvr(only_tagged, only_tagged, tagged);
        assert!(errors(&ok).is_empty() && warnings(&ok).is_empty(), "{ok:?}");
        // Three replicas, only `a` records an untagged stream.
        let w = warnings(&with_node_dvr(only_tagged, only_tagged, plain));
        assert!(
            w.contains("streams[0].placement.dvr.replicas") && w.contains("only 1 member"),
            "{w}"
        );
        // Nobody records it.
        let w = warnings(&with_node_dvr(
            only_tagged,
            r#"{ "record": "none" }"#,
            plain,
        ));
        assert!(w.contains("streams[0].placement.dvr.replicas"), "{w}");
        let none = r#"{ "record": "none" }"#;
        let three_none = format!(
            r#"{{ "version": 1, "http": {{ "listeners": {LISTENERS} }}, "streams": {plain},
                "cluster": {{ "id": "a", "secret": "{SECRET}", "allow_plaintext": true,
                  "groups": [ {{ "id": "rec", "nodes": ["b", "c"], "roles": ["dvr", "ingest"] }} ],
                  "nodes": [
                    {{ "id": "a", "url": "http://127.0.0.1:18001", "roles": ["controller"] }},
                    {{ "id": "b", "url": "http://127.0.0.1:18011", "roles": ["controller", "dvr", "ingest"], "dvr": {none} }},
                    {{ "id": "c", "url": "http://127.0.0.1:18021", "roles": ["controller", "dvr", "ingest"], "dvr": {none} }}
                  ] }} }}"#
        );
        let config: crate::Config = serde_json::from_str(&three_none).expect("model");
        let w = warnings(&crate::validate(&config));
        assert!(
            w.contains("streams[0].dvr") && w.contains("nothing of it is recorded"),
            "{w}"
        );
        // A written node proxy with an encrypted archive, a written node redirect without a
        // play_url, an empty selection and a retention of 0.
        let found = with_node_dvr(
            r#"{ "fallback": "proxy", "record": {} }"#,
            r#"{ "fallback": "redirect", "retention_h": 0 }"#,
            enc,
        );
        let w = warnings(&found);
        assert!(
            w.contains("streams[0].dvr.encryption")
                && w.contains("cluster.nodes[1].dvr.fallback is proxy"),
            "{w}"
        );
        assert!(
            w.contains("cluster.nodes[2].dvr.fallback") && w.contains("play_url"),
            "{w}"
        );
        assert!(w.contains("cluster.nodes[1].dvr.record"), "{w}");
        let e = errors(&found).join("\n");
        assert!(e.contains("cluster.nodes[2].dvr.retention_h"), "{e}");
    }

    #[test]
    fn the_balancer_settings_are_checked_and_warn_where_they_cannot_work() {
        let warnings = |list: &[Issue]| -> String {
            list.iter()
                .filter(|i| !i.is_error())
                .map(ToString::to_string)
                .collect::<Vec<_>>()
                .join("\n")
        };
        let default: crate::Config =
            serde_json::from_str(&format!(r#"{{ "version": 1, "cluster": {} }}"#, three("")))
                .unwrap();
        assert_eq!(
            default.cluster.as_ref().unwrap().balancer,
            crate::model::BalancerSettings::default()
        );
        assert!((default.cluster.as_ref().unwrap().balancer.max_load - 0.85).abs() < 1e-9);
        // Out of range and an empty zone are errors.
        for bad in [0.0, 0.01, 1.5, -1.0] {
            let e = errors(&placed(
                &format!(r#""balancer": {{ "max_load": {bad} }},"#),
                "[]",
                "[]",
            ))
            .join("\n");
            assert!(e.contains("cluster.balancer.max_load"), "{bad}: {e}");
        }
        let e = errors(&placed(
            r#""balancer": { "zones": [ { "cidr": "10.0.0.0/8", "zone": " " } ] },"#,
            "[]",
            "[]",
        ))
        .join("\n");
        assert!(e.contains("cluster.balancer.zones[0].zone"), "{e}");
        // Settings without a balancer node have no effect.
        let w = warnings(&placed(r#""balancer": { "max_load": 0.5 },"#, "[]", "[]"));
        assert!(
            w.contains("cluster.balancer") && w.contains("balancer role"),
            "{w}"
        );
        // With a balancer: a delivery node without play_url and a zone no node has are warned.
        let nodes = r#""nodes": [
              { "id": "a", "url": "http://127.0.0.1:18001", "roles": ["controller", "balancer"] },
              { "id": "b", "url": "http://127.0.0.1:18011", "roles": ["controller"] },
              { "id": "c", "url": "http://127.0.0.1:18021", "roles": ["controller", "deliver"],
                "zone": "west" } ]"#;
        let text = format!(
            r#"{{ "version": 1, "http": {{ "listeners": {LISTENERS} }},
                "cluster": {{ "id": "a", "secret": "{SECRET}", "allow_plaintext": true,
                  "balancer": {{ "zones": [ {{ "cidr": "10.0.0.0/8", "zone": "west" }},
                                            {{ "cidr": "172.16.0.0/12", "zone": "moon" }} ] }},
                  {nodes} }} }}"#
        );
        let config: crate::Config = serde_json::from_str(&text).unwrap();
        let issues = crate::validate(&config);
        assert!(errors(&issues).is_empty(), "{issues:?}");
        let w = warnings(&issues);
        assert!(w.contains("cluster.nodes[2].play_url"), "{w}");
        assert!(w.contains("zones[1].zone") && w.contains("moon"), "{w}");
        assert!(!w.contains("zones[0]"), "{w}");
        // On the balancer node itself an output below /lb/ cannot be reached.
        let with_stream = text.replace(
            r#""cluster":"#,
            r#""streams": [ { "id": "s1", "inputs": [ { "id": "i", "type": "udp", "address": "239.255.0.1" } ],
                  "outputs": [ { "type": "http_ts", "id": "t", "path": "/lb/s1.ts" } ] } ],
                "cluster":"#,
        );
        let config: crate::Config = serde_json::from_str(&with_stream).unwrap();
        let w = warnings(&crate::validate(&config));
        assert!(
            w.contains("streams[0].outputs[0].path") && w.contains("/lb/"),
            "{w}"
        );
        // Not on a node without the balancer role.
        let other = with_stream.replace(r#""id": "a", "secret""#, r#""id": "b", "secret""#);
        let config: crate::Config = serde_json::from_str(&other).unwrap();
        let w = warnings(&crate::validate(&config));
        assert!(!w.contains("outputs[0].path"), "{w}");
        // A balancer without any delivery node.
        let text = text.replace(r#", "deliver""#, "");
        let config: crate::Config = serde_json::from_str(&text).unwrap();
        let w = warnings(&crate::validate(&config));
        assert!(w.contains("no node has the deliver role"), "{w}");
    }

    #[test]
    fn transcoder_placement_and_placement_without_cluster() {
        let t = r#"[ { "id": "t1", "source": "s1", "placement": { "group": "in", "cpu": -1 } } ]"#;
        let s = r#"[ { "id": "s1", "inputs": [ { "id": "i", "type": "udp", "address": "239.255.0.1" } ] } ]"#;
        let e = errors(&placed(GROUPS, s, t)).join("\n");
        assert!(
            e.contains("transcoders[0].placement.group") && e.contains("role transcode"),
            "{e}"
        );
        assert!(e.contains("transcoders[0].placement.cpu"), "{e}");
        let text = format!(
            r#"{{ "version": 1, "streams": {} }}"#,
            placed_stream(r#"{ "ingest": "in" }"#)
        );
        let config: crate::Config = serde_json::from_str(&text).expect("model");
        let issues = crate::validate(&config);
        assert!(errors(&issues).is_empty(), "{issues:?}");
        assert!(
            issues
                .iter()
                .any(|i| i.to_string().contains("streams[0].placement")
                    && i.to_string().contains("without a cluster")),
            "{issues:?}"
        );
    }

    fn with_transport(cluster_extra: &str, link: &str) -> Vec<Issue> {
        let text = format!(
            r#"{{ "version": 1, "http": {{ "listeners": {LISTENERS} }}, "link": {link},
                "cluster": {} }}"#,
            three(cluster_extra)
        );
        let config: crate::Config = serde_json::from_str(&text).expect("model");
        crate::validate(&config)
    }

    #[test]
    fn transport_rules_name_nodes_groups_and_zones_that_exist() {
        let ok = with_transport(
            r#""transport_rules": [
                 { "a": ["a"], "b": ["b", "g1"], "transport": "srt", "latency_ms": 300 },
                 { "a": ["b"], "b": ["c"], "transport": "http" } ],
               "groups": [ { "id": "g1", "nodes": ["b", "c"] } ],"#,
            r#"{ "srt_port": 9100 }"#,
        );
        assert!(errors(&ok).is_empty(), "{ok:?}");
        let ok = with_transport(
            r#""transport_rules": [ { "a": ["zone:east"], "b": ["zone:west"], "transport": "srt" } ],"#,
            r#"{ "srt_port": 9100 }"#,
        );
        let e = errors(&ok).join("\n");
        assert!(
            e.contains("transport_rules[0].a[0]") && e.contains("zone"),
            "no node has these zones: {e}"
        );
        let bad = with_transport(
            r#""transport_rules": [
                 { "a": [], "b": ["ghost", "b", "b"], "transport": "http", "latency_ms": 300 },
                 { "a": ["a"], "b": ["b"], "transport": "srt", "latency_ms": 5 } ],
               "srt_latency_ms": 20000,"#,
            r#"{ "srt_port": 9100 }"#,
        );
        let e = errors(&bad).join("\n");
        assert!(e.contains("transport_rules[0].a:"), "{e}");
        assert!(
            e.contains("transport_rules[0].b[0]") && e.contains("ghost"),
            "{e}"
        );
        assert!(
            e.contains("transport_rules[0].b[2]") && e.contains("twice"),
            "{e}"
        );
        assert!(
            e.contains("transport_rules[0].latency_ms") && e.contains("only for the srt"),
            "{e}"
        );
        assert!(e.contains("transport_rules[1].latency_ms"), "{e}");
        assert!(e.contains("cluster.srt_latency_ms"), "{e}");
    }

    #[test]
    fn a_node_with_srt_hops_needs_its_srt_listener() {
        let rules = r#""transport_rules": [ { "a": ["a"], "b": ["b"], "transport": "srt" } ],"#;
        // Without a port the listener picks one by itself; only a listener turned off fails.
        assert!(errors(&with_transport(rules, "{}")).is_empty());
        let off = r#"{ "srt_port": 0 }"#;
        let e = errors(&with_transport(rules, off)).join("\n");
        assert!(
            e.contains("cluster.transport_rules[0]") && e.contains("link.srt"),
            "{e}"
        );
        assert!(errors(&with_transport(rules, r#"{ "srt_port": 9100 }"#)).is_empty());
        // The default transport counts too, and so does a rule that keeps one hop on HTTP only
        // when every hop of this node is covered by it.
        let e = errors(&with_transport(r#""transport": "srt","#, off)).join("\n");
        assert!(
            e.contains("cluster.transport:") || e.contains("cluster.transport "),
            "{e}"
        );
        let all_http = r#""transport": "srt",
            "transport_rules": [ { "a": ["a"], "b": ["b", "c"], "transport": "http" } ],"#;
        assert!(errors(&with_transport(all_http, off)).is_empty());
        // A rule between two other nodes does not concern this node.
        let others = r#""transport_rules": [ { "a": ["b"], "b": ["c"], "transport": "srt" } ],"#;
        assert!(errors(&with_transport(others, off)).is_empty());
        // A latency nobody uses is a warning.
        let w = with_transport(r#""srt_latency_ms": 300,"#, "{}");
        assert!(
            w.iter()
                .any(|i| !i.is_error() && i.to_string().contains("cluster.srt_latency_ms")),
            "{w:?}"
        );
    }

    #[test]
    fn a_rule_without_a_pair_of_different_nodes_is_flagged() {
        let w = with_transport(
            r#""transport_rules": [ { "a": ["a"], "b": ["a"], "transport": "http" } ],"#,
            "{}",
        );
        assert!(
            w.iter()
                .any(|i| !i.is_error() && i.to_string().contains("transport_rules[0]")),
            "{w:?}"
        );
    }

    #[test]
    fn a_multiplex_that_pushes_in_a_cluster_names_one_node() {
        let mux = |cluster: &str| {
            format!(
                r#"{{ "version": 1, "http": {{ "listeners": {LISTENERS} }},
                    "streams": [ {{ "id": "s1", "inputs": [ {{ "id": "i", "type": "udp", "address": "239.255.0.1" }} ] }} ],
                    "multiplexes": [ {{ "id": "m1", "tsid": 1, "onid": 1, "bitrate_kbps": 10000,
                        "services": [ {{ "stream": "s1", "service_id": 1 }} ],
                        "outputs": [ {{ "type": "udp", "id": "mc", "address": "239.9.9.9", "port": 1234 }} ]
                        {cluster} }} ],
                    "cluster": {} }}"#,
                three("")
            )
        };
        let check = |text: String| {
            let config: crate::Config = serde_json::from_str(&text).expect("model");
            errors(&crate::validate(&config))
        };
        let e = check(mux("")).join("\n");
        assert!(
            e.contains("multiplexes[0].cluster.nodes") && e.contains("exactly one"),
            "{e}"
        );
        let ok = check(mux(r#", "cluster": { "nodes": ["a"] }"#));
        assert!(!ok.iter().any(|e| e.contains("cluster.nodes")), "{ok:?}");
        let e = check(mux(r#", "cluster": { "nodes": ["a", "b"] }"#)).join("\n");
        assert!(e.contains("exactly one"), "{e}");
        let e = check(mux(r#", "cluster": { "nodes": ["zz"] }"#)).join("\n");
        assert!(e.contains("multiplexes[0].cluster.nodes[0]"), "{e}");
    }

    #[test]
    fn a_placed_multiplex_names_a_group_that_ingests() {
        let mux = |extra: &str| {
            let text = format!(
                r#"{{ "version": 1, "http": {{ "listeners": {LISTENERS} }},
                    "streams": [ {{ "id": "s1", "inputs": [ {{ "id": "i", "type": "udp", "address": "239.255.0.1" }} ] }} ],
                    "multiplexes": [ {{ "id": "m1", "tsid": 1, "onid": 1, "bitrate_kbps": 10000, "network_id": 1, "network_name": "n",
                        "services": [ {{ "stream": "s1", "service_id": 1 }} ],
                        "outputs": [ {{ "type": "udp", "id": "mc", "address": "239.9.9.9", "port": 1234 }} ]
                        {extra} }} ],
                    "cluster": {} }}"#,
                three(GROUPS)
            );
            let config: crate::Config = serde_json::from_str(&text).expect("model");
            errors(&crate::validate(&config))
        };
        // A placement replaces cluster.nodes for a multiplex that pushes.
        let ok = mux(r#", "placement": { "group": "in", "priority": 3, "adapters": ["mod1"] }"#);
        assert!(ok.is_empty(), "{ok:?}");
        let e = mux(
            r#", "placement": { "group": "edge", "priority": 2000, "adapters": ["x", "x", ""], "zone": "mars" }"#,
        )
        .join("\n");
        assert!(
            e.contains("multiplexes[0].placement.group") && e.contains("role ingest"),
            "{e}"
        );
        assert!(e.contains("multiplexes[0].placement.priority"), "{e}");
        assert!(
            e.contains("multiplexes[0].placement.adapters[1]") && e.contains("twice"),
            "{e}"
        );
        assert!(e.contains("multiplexes[0].placement.adapters[2]"), "{e}");
        assert!(e.contains("multiplexes[0].placement.zone"), "{e}");
        let e = mux(r#", "placement": { "group": "nope" }"#).join("\n");
        assert!(e.contains("multiplexes[0].placement.group"), "{e}");
        // Not both.
        let e =
            mux(r#", "placement": { "group": "in" }, "cluster": { "nodes": ["a"] }"#).join("\n");
        assert!(
            e.contains("multiplexes[0].cluster.nodes") && e.contains("placement"),
            "{e}"
        );
        // Several nodes still need a placement.
        let e = mux(r#", "cluster": { "nodes": ["a", "b"] }"#).join("\n");
        assert!(e.contains("needs a placement"), "{e}");
    }

    #[test]
    fn a_multiplex_with_a_scrambled_service_in_a_cluster_needs_one_node_or_a_placement() {
        let mux = |extra: &str| {
            let text = format!(
                r#"{{ "version": 1, "http": {{ "listeners": {LISTENERS} }},
                    "cas": [ {{ "id": "c1", "super_cas_id": "00010000", "ecmg": {{ "host": "127.0.0.1", "port": 2000, "channel_id": 1 }} }} ],
                    "streams": [ {{ "id": "s1", "inputs": [ {{ "id": "i", "type": "udp", "address": "239.255.0.1" }} ] }} ],
                    "multiplexes": [ {{ "id": "m1", "tsid": 1, "onid": 1, "bitrate_kbps": 10000, "network_id": 1, "network_name": "n",
                        "services": [ {{ "stream": "s1", "service_id": 1, "scramble": {{ "cas": [ {{ "id": "c1" }} ] }} }} ],
                        "outputs": [ {{ "type": "http_ts", "id": "play" }} ]
                        {extra} }} ],
                    "cluster": {} }}"#,
                three(GROUPS)
            );
            let config: crate::Config = serde_json::from_str(&text).expect("model");
            errors(&crate::validate(&config))
                .into_iter()
                .filter(|e| {
                    e.contains("multiplexes[0].cluster") || e.contains("multiplexes[0].placement")
                })
                .collect::<Vec<_>>()
        };
        let e = mux("").join("\n");
        assert!(e.contains("Simulcrypt"), "{e}");
        assert!(mux(r#", "cluster": { "nodes": ["a"] }"#).is_empty());
        assert!(mux(r#", "placement": { "group": "in" }"#).is_empty());
    }

    #[test]
    fn a_standby_pair_refuses_a_multiplex_placement() {
        let text = format!(
            r#"{{ "version": 1, "http": {{ "listeners": {LISTENERS} }},
                "streams": [ {{ "id": "s1", "inputs": [ {{ "id": "i", "type": "udp", "address": "239.255.0.1" }} ] }} ],
                "multiplexes": [ {{ "id": "m1", "tsid": 1, "onid": 1, "bitrate_kbps": 10000, "network_id": 1, "network_name": "n",
                    "services": [ {{ "stream": "s1", "service_id": 1 }} ],
                    "placement": {{ "group": "g" }} }} ],
                "cluster": {{ "id": "a", "secret": "{SECRET}", "allow_plaintext": true,
                  "nodes": [ {{ "id": "a", "url": "http://127.0.0.1:18001" }},
                             {{ "id": "b", "url": "http://127.0.0.1:18011" }} ],
                  "groups": [ {{ "id": "g", "nodes": ["a", "b"], "roles": ["ingest"] }} ],
                  "standby": {{ "peer": "b" }} }} }}"#
        );
        let config: crate::Config = serde_json::from_str(&text).expect("model");
        let e = errors(&crate::validate(&config)).join("\n");
        assert!(
            e.contains("multiplexes[0].placement") && e.contains("hot-standby"),
            "{e}"
        );
    }

    #[test]
    fn an_unplaced_stream_that_pushes_in_a_cluster_is_a_warning() {
        let warned = |streams: &str| {
            placed(GROUPS, streams, "[]")
                .iter()
                .any(|i| !i.is_error() && i.to_string().contains("sent by every node"))
        };
        let pushes = r#"[ { "id": "s1", "inputs": [ { "id": "i", "type": "udp", "address": "239.255.0.1" } ],
              "outputs": [ { "type": "udp", "id": "mc", "address": "239.9.9.9", "port": 1234 } ] } ]"#;
        assert!(warned(pushes));
        let one = r#"[ { "id": "s1", "inputs": [ { "id": "i", "type": "udp", "address": "239.255.0.1" } ],
              "cluster": { "nodes": ["a"] },
              "outputs": [ { "type": "udp", "id": "mc", "address": "239.9.9.9", "port": 1234 } ] } ]"#;
        assert!(!warned(one));
        let placed_stream = r#"[ { "id": "s1", "inputs": [ { "id": "i", "type": "udp", "address": "239.255.0.1" } ],
              "placement": { "ingest": "in", "deliver": ["edge"] },
              "outputs": [ { "type": "udp", "id": "mc", "address": "239.9.9.9", "port": 1234 } ] } ]"#;
        assert!(!warned(placed_stream));
    }

    #[test]
    fn an_output_stage_without_placement_is_a_warning() {
        let streams = r#"[ { "id": "s1", "inputs": [ { "id": "i", "type": "udp", "address": "239.255.0.1" } ],
              "outputs": [ { "type": "hls", "id": "h", "stage": "ingest" } ] } ]"#;
        let issues = placed(GROUPS, streams, "[]");
        assert!(errors(&issues).is_empty(), "{issues:?}");
        assert!(
            issues
                .iter()
                .any(|i| i.to_string().contains("streams[0].outputs[0].stage")),
            "{issues:?}"
        );
        let placed_ok = placed(
            GROUPS,
            r#"[ { "id": "s1", "inputs": [ { "id": "i", "type": "udp", "address": "239.255.0.1" } ],
              "outputs": [ { "type": "hls", "id": "h", "stage": "ingest" } ],
              "placement": { "ingest": "in", "deliver": ["edge"] } } ]"#,
            "[]",
        );
        assert!(
            !placed_ok.iter().any(|i| i.to_string().contains(".stage")),
            "{placed_ok:?}"
        );
    }

    #[test]
    fn sync_lists_are_checked_with_their_paths() {
        let ok = three(
            r#""sync": { "share": ["auth", "streams:tag=news"] },
               "groups": [ { "id": "g1", "nodes": ["a", "b"], "sync": { "share": ["epg"], "exclude": ["epg.sources"] } } ],"#,
        );
        assert!(errors(&issues(&ok, LISTENERS)).is_empty());
        let bad = three(r#""sync": { "share": ["http", "settings"] },"#);
        let e = errors(&issues(&bad, LISTENERS));
        assert_eq!(e.len(), 2, "{e:?}");
        assert!(e.iter().all(|m| m.starts_with("cluster.sync")), "{e:?}");
        // Two groups of node a both share epg.
        let conflict = three(
            r#""groups": [
                 { "id": "g1", "nodes": ["a", "b"], "sync": { "share": ["epg"] } },
                 { "id": "g2", "nodes": ["a", "c"], "sync": { "share": ["epg.sources"] } } ],"#,
        );
        let e = errors(&issues(&conflict, LISTENERS));
        assert!(
            e.iter()
                .any(|m| m.starts_with("cluster.groups") && m.contains("g1 and g2")),
            "{e:?}"
        );
        // A stream limited to a node that does not exist.
        let text = format!(
            r#"{{ "version": 1, "http": {{ "listeners": {LISTENERS} }}, "cluster": {},
                 "streams": [ {{ "id": "s", "cluster": {{ "nodes": ["a", "zz"] }},
                   "inputs": [ {{ "type": "file", "id": "f", "path": "/a.ts" }} ] }} ] }}"#,
            three("")
        );
        let config: crate::Config = serde_json::from_str(&text).expect("model");
        let e = errors(&crate::validate(&config));
        assert!(
            e.iter()
                .any(|m| m.starts_with("streams[0].cluster.nodes[1]")),
            "{e:?}"
        );
    }

    fn with_node_sync(share: &str, sync_b: &str, roles_b: &str) -> Vec<Issue> {
        // An odd number of controller candidates.
        let roles_c = if roles_b.contains("controller") {
            r#"["controller"]"#
        } else {
            r#"["ingest"]"#
        };
        let text = format!(
            r#"{{ "version": 1, "http": {{ "listeners": {LISTENERS} }},
                "cluster": {{ "id": "a", "secret": "{SECRET}", "allow_plaintext": true,
                  "sync": {share},
                  "nodes": [
                    {{ "id": "a", "url": "http://127.0.0.1:18001", "roles": ["controller"] }},
                    {{ "id": "c", "url": "http://127.0.0.1:18021", "roles": {roles_c} }}
                  ] }},
                "nodes": [ {{ "id": "b", "relation": "neighbor", "url": "http://127.0.0.1:18011",
                  "roles": {roles_b}, "sync": {sync_b} }} ] }}"#
        );
        let config = crate::parse_str(&text).expect("model");
        crate::validate(&config)
    }

    fn at<'a>(list: &'a [Issue], path: &str) -> Vec<&'a Issue> {
        list.iter().filter(|i| i.path == path).collect()
    }

    #[test]
    fn a_node_sync_takes_less_and_says_what_has_no_effect() {
        let share = r#"{ "share": ["streams", "users", "epg"] }"#;
        let ok = with_node_sync(
            share,
            r#"{ "streams": { "tags": ["hd"] }, "local": ["users", "epg.sources"], "own": ["inputs"] }"#,
            r#"["ingest"]"#,
        );
        assert!(ok.is_empty(), "{ok:?}");
        // Parts that are not shared with the node, and entries named in `local`.
        let found = with_node_sync(
            share,
            r#"{ "multiplexes": "none", "transcoders": { "tags": ["x"] },
                 "local": ["auth", "streams:tag=x", "epg.nope"] }"#,
            r#"["ingest"]"#,
        );
        assert!(
            !at(&found, "nodes[0].sync.multiplexes")[0].is_error(),
            "{found:?}"
        );
        assert!(
            at(&found, "nodes[0].sync.transcoders")[0].is_error(),
            "{found:?}"
        );
        assert!(
            !at(&found, "nodes[0].sync.local[0]")[0].is_error(),
            "{found:?}"
        );
        assert!(
            at(&found, "nodes[0].sync.local[1]")[0].is_error(),
            "{found:?}"
        );
        assert!(
            at(&found, "nodes[0].sync.local[2]")[0].is_error(),
            "{found:?}"
        );
        // A controller candidate that takes less is warned about.
        let found = with_node_sync(share, r#"{ "streams": "none" }"#, r#"["controller"]"#);
        let w = at(&found, "nodes[0].sync");
        assert!(
            w[0].message
                .contains("controller candidate b does not take all shared channels"),
            "{found:?}"
        );
        assert!(!w[0].is_error());
        // `own` of the cluster: the controller keeps the fields too.
        let found = with_node_sync(
            r#"{ "share": ["streams"], "own": ["inputs", "inputs"] }"#,
            "{}",
            r#"["ingest"]"#,
        );
        assert!(!at(&found, "cluster.sync.own")[0].is_error(), "{found:?}");
        assert!(at(&found, "cluster.sync.own[1]")[0].is_error(), "{found:?}");
    }

    fn pair(standby: &str, roles: &str, streams: &str) -> Vec<Issue> {
        let text = format!(
            r#"{{ "version": 1, "http": {{ "listeners": {LISTENERS} }}, "streams": {streams},
                "cluster": {{ "id": "a", "secret": "{SECRET}", "allow_plaintext": true,
                  "standby": {standby},
                  "nodes": [
                    {{ "id": "a", "url": "http://127.0.0.1:18001", "roles": {roles} }},
                    {{ "id": "b", "url": "http://127.0.0.1:18011", "roles": {roles} }}
                  ] }} }}"#
        );
        let config: crate::Config = serde_json::from_str(&text).expect("model");
        crate::validate(&config)
    }

    #[test]
    fn a_standby_pair_is_two_nodes_without_controller_or_placement() {
        let pushes = r#"[ { "id": "s1", "inputs": [ { "id": "i", "type": "udp", "address": "239.255.0.1" } ],
              "outputs": [ { "type": "udp", "id": "mc", "address": "239.9.9.9", "port": 1234 },
                           { "type": "hls", "id": "h", "standby": "active_only" } ] } ]"#;
        let ok = pair(
            r#"{ "peer": "b", "witness": ["tcp://192.0.2.1:22", "http://192.0.2.2/", "tcp://[2001:db8::1]:80"] }"#,
            r#"["ingest"]"#,
            pushes,
        );
        assert!(errors(&ok).is_empty(), "{ok:?}");
        assert!(
            !ok.iter()
                .any(|i| i.to_string().contains("sent by every node")
                    || i.to_string().contains("controller role")
                    || i.to_string().contains("standby")),
            "{ok:?}"
        );
        let bad = errors(&pair(
            r#"{ "peer": "a", "dead_after_ms": 900, "priority": 2000, "preempt_delay_ms": 4000000, "witness": ["ftp://x", "tcp://h:0"] }"#,
            r#"["controller"]"#,
            r#"[ { "id": "s1", "inputs": [ { "id": "i", "type": "udp", "address": "239.255.0.1" } ],
                  "placement": { "ingest": "g" } } ]"#,
        ));
        for needle in [
            "cluster.standby.peer",
            "cluster.nodes[0].roles",
            "streams[0].placement",
            "cluster.standby.dead_after_ms",
            "cluster.standby.priority",
            "cluster.standby.preempt_delay_ms",
            "cluster.standby.witness[0]",
            "cluster.standby.witness[1]",
        ] {
            assert!(bad.iter().any(|e| e.contains(needle)), "{needle}: {bad:?}");
        }
        let unknown = errors(&pair(r#"{ "peer": "z" }"#, "[]", "[]"));
        assert!(
            unknown.iter().any(|e| e.contains("cluster.standby.peer")),
            "{unknown:?}"
        );
        // Without witnesses: a warning, not an error.
        let bare = pair(r#"{ "peer": "b" }"#, "[]", "[]");
        assert!(errors(&bare).is_empty(), "{bare:?}");
        assert!(
            bare.iter().any(|i| i.to_string().contains("no witnesses")),
            "{bare:?}"
        );
        // Three nodes are not a pair.
        let three_nodes = placed(
            r#""standby": { "peer": "b", "witness": ["tcp://192.0.2.1:22"] },"#,
            "[]",
            "[]",
        );
        assert!(
            errors(&three_nodes)
                .iter()
                .any(|e| e.contains("exactly two nodes")),
            "{three_nodes:?}"
        );
    }

    #[test]
    fn a_udp_source_address_matches_the_family_of_the_destination() {
        let stream = |source: &str| {
            format!(
                r#"[ {{ "id": "s1", "inputs": [ {{ "id": "i", "type": "udp", "address": "239.255.0.1" }} ],
                  "outputs": [ {{ "type": "udp", "id": "mc", "address": "232.1.1.1", "port": 1234,
                                 "source_address": "{source}" }} ] }} ]"#
            )
        };
        let ok = pair(
            r#"{ "peer": "b", "witness": ["tcp://192.0.2.1:22"] }"#,
            "[]",
            &stream("192.0.2.10"),
        );
        assert!(errors(&ok).is_empty(), "{ok:?}");
        for bad in ["2001:db8::1", "239.1.1.1", "0.0.0.0"] {
            let e = errors(&pair(r#"{ "peer": "b" }"#, "[]", &stream(bad)));
            assert!(
                e.iter().any(|m| m.contains("outputs[0].source_address")),
                "{bad}: {e:?}"
            );
        }
    }

    #[test]
    fn an_output_standby_without_a_pair_is_a_warning() {
        let streams = r#"[ { "id": "s1", "inputs": [ { "id": "i", "type": "udp", "address": "239.255.0.1" } ],
              "outputs": [ { "type": "udp", "id": "mc", "address": "239.9.9.9", "port": 1234, "standby": "always" } ] } ]"#;
        let issues = placed(GROUPS, streams, "[]");
        assert!(
            issues
                .iter()
                .any(|i| !i.is_error() && i.to_string().contains("outputs[0].standby")),
            "{issues:?}"
        );
    }

    #[test]
    fn a_valid_cluster_has_no_errors() {
        let list = issues(&three(""), LISTENERS);
        assert!(errors(&list).is_empty(), "{list:?}");
        assert!(
            load_str(&format!(
                r#"{{ "version": 1, "http": {{ "listeners": {LISTENERS} }}, "cluster": {} }}"#,
                three("")
            ))
            .is_ok()
        );
    }

    #[test]
    fn own_id_must_be_listed_and_ids_unique() {
        let text = format!(
            r#"{{ "id": "x", "secret": "{SECRET}", "allow_plaintext": true,
                "nodes": [ {{ "id": "a", "url": "http://h1:1" }}, {{ "id": "a", "url": "http://h2:1" }} ] }}"#
        );
        let e = errors(&issues(&text, LISTENERS));
        assert!(e.iter().any(|m| m.starts_with("cluster.id:")), "{e:?}");
        assert!(
            e.iter().any(|m| m.starts_with("cluster.nodes[1].id:")),
            "{e:?}"
        );
    }

    #[test]
    fn controllers_must_be_one_three_or_five() {
        let text = format!(
            r#"{{ "id": "a", "secret": "{SECRET}", "allow_plaintext": true,
                "nodes": [ {{ "id": "a", "url": "http://h1:1", "roles": ["controller"] }},
                           {{ "id": "b", "url": "http://h2:1", "roles": ["controller"] }} ] }}"#
        );
        let e = errors(&issues(&text, LISTENERS));
        assert!(e.iter().any(|m| m.contains("even number")), "{e:?}");
    }

    #[test]
    fn group_roles_must_be_held_by_members_and_members_exist() {
        let groups = r#""groups": [ { "id": "edge", "nodes": ["c", "zz"], "roles": ["deliver"] },
                                    { "id": "in", "nodes": ["a", "b"], "roles": ["ingest"] } ],"#;
        let e = errors(&issues(&three(groups), LISTENERS));
        assert!(
            e.iter()
                .any(|m| m.starts_with("cluster.groups[0].nodes[1]")),
            "{e:?}"
        );
        assert!(
            e.iter()
                .any(|m| m.starts_with("cluster.groups[1].nodes[1]") && m.contains("ingest")),
            "{e:?}"
        );
        assert!(
            !e.iter()
                .any(|m| m.starts_with("cluster.groups[0].nodes[0]")),
            "{e:?}"
        );
    }

    #[test]
    fn a_group_cannot_have_the_id_of_a_node() {
        let groups = r#""groups": [ { "id": "b", "nodes": ["a", "c"] } ],"#;
        let e = errors(&issues(&three(groups), LISTENERS));
        assert!(
            e.iter().any(|m| m.starts_with("cluster.groups[0].id")),
            "{e:?}"
        );
    }

    #[test]
    fn plaintext_needs_an_explicit_opt_in() {
        let text = three("").replace(r#""allow_plaintext": true,"#, "");
        let e = errors(&issues(&text, LISTENERS));
        assert_eq!(e.len(), 3, "{e:?}");
        assert!(e[0].contains("allow_plaintext"), "{e:?}");
        let https = text.replace("http://", "https://");
        assert!(errors(&issues(&https, LISTENERS)).is_empty());
    }

    #[test]
    fn tls_needs_https_and_a_dedicated_listener() {
        let tls = r#""tls": { "ca": "ca.pem", "cert": "c.pem", "key": "k.pem" },"#;
        let listeners = r#"[ { "bind": "127.0.0.1:18001", "roles": ["cluster", "api"] } ]"#;
        let e = errors(&issues(&three(tls), listeners));
        assert!(e.iter().any(|m| m.contains("must be https://")), "{e:?}");
        assert!(
            e.iter().any(|m| m.starts_with("http.listeners[0].roles")),
            "{e:?}"
        );
    }

    #[test]
    fn a_cluster_listener_is_required_and_secrets_are_checked() {
        let short = three("").replace(SECRET, "short");
        let e = errors(&issues(&short, r#"[ { "bind": "127.0.0.1:18000" } ]"#));
        assert!(e.iter().any(|m| m.starts_with("http.listeners:")), "{e:?}");
        assert!(e.iter().any(|m| m.starts_with("cluster.secret:")), "{e:?}");
    }

    #[test]
    fn next_secret_is_checked_like_the_others() {
        let with = |extra: &str| {
            three("").replace(
                r#""allow_plaintext": true,"#,
                &format!(r#""allow_plaintext": true, {extra}"#),
            )
        };
        let list = issues(&with(r#""next_secret": "short","#), LISTENERS);
        assert!(
            errors(&list)
                .iter()
                .any(|m| m.starts_with("cluster.next_secret:")),
            "{list:?}"
        );
        let list = issues(&with(&format!(r#""next_secret": "{SECRET}","#)), LISTENERS);
        assert!(errors(&list).is_empty(), "{list:?}");
        assert!(
            list.iter()
                .any(|i| i.path == "cluster.next_secret" && !i.is_error()),
            "{list:?}"
        );
    }

    #[test]
    fn at_most_64_nodes() {
        let nodes: Vec<String> = (0..65)
            .map(|i| format!(r#"{{ "id": "n{i}", "url": "http://h{i}:1" }}"#))
            .collect();
        let text = format!(
            r#"{{ "id": "n0", "secret": "{SECRET}", "allow_plaintext": true, "nodes": [{}] }}"#,
            nodes.join(",")
        );
        let e = errors(&issues(&text, LISTENERS));
        assert!(e.iter().any(|m| m.contains("at most 64")), "{e:?}");
    }

    #[test]
    fn a_cluster_role_without_cluster_is_a_warning() {
        let config: crate::Config = serde_json::from_str(&format!(
            r#"{{ "version": 1, "http": {{ "listeners": {LISTENERS} }} }}"#
        ))
        .expect("model");
        let list = crate::validate(&config);
        assert!(errors(&list).is_empty());
        assert!(
            list.iter()
                .any(|i| i.path == "http.listeners" && !i.is_error())
        );
    }

    #[test]
    fn the_example_config_is_valid() {
        let path = std::path::PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .join("../../examples/cluster.json");
        let loaded = crate::load_file(&path).expect("example loads");
        let e = errors(&crate::validate(&loaded.config));
        assert!(e.is_empty(), "{e:?}");
        let cluster = loaded.config.cluster.expect("cluster");
        assert_eq!(cluster.groups_of("edge-1"), vec!["edge".to_owned()]);
    }

    #[test]
    fn secrets_are_redacted_and_restored() {
        let text = three("").replace(
            r#""allow_plaintext": true,"#,
            r#""allow_plaintext": true, "previous_secret": "old-secret-of-enough-length-0000",
                "next_secret": "next-secret-of-enough-length-0000","#,
        );
        let config: crate::Config = serde_json::from_str(&format!(
            r#"{{ "version": 1, "http": {{ "listeners": {LISTENERS} }}, "cluster": {text} }}"#
        ))
        .expect("model");
        let current = serde_json::to_value(&config).expect("json");
        let mut shown = current.clone();
        crate::redact::redact(&mut shown);
        assert_eq!(shown["cluster"]["secret"], crate::redact::REDACTED);
        assert_eq!(shown["cluster"]["previous_secret"], crate::redact::REDACTED);
        assert_eq!(shown["cluster"]["next_secret"], crate::redact::REDACTED);
        assert!(!shown.to_string().contains(SECRET));
        let issues = crate::redact::restore(&mut shown, &current, "");
        assert!(issues.is_empty(), "{issues:?}");
        assert_eq!(shown, current);
    }

    #[test]
    fn identity_changes_need_a_restart_and_the_rest_is_live() {
        use crate::diff::{Section, SectionAction, diff};
        let base: crate::Config = serde_json::from_str(&format!(
            r#"{{ "version": 1, "http": {{ "listeners": {LISTENERS} }}, "cluster": {} }}"#,
            three("")
        ))
        .expect("model");
        let mut live = base.clone();
        if let Some(c) = live.cluster.as_mut() {
            c.dead_after_ms = 5000;
            c.nodes[1].zone = Some("ams".into());
        }
        let d = diff(&base, &live);
        let s: Vec<_> = d
            .sections
            .iter()
            .filter(|s| s.section == Section::Cluster)
            .collect();
        assert_eq!(s.len(), 1);
        assert_eq!(s[0].action, SectionAction::Live);
        assert_eq!(s[0].fields, vec!["cluster.dead_after_ms", "cluster.nodes"]);
        // The secrets apply at once (task 18.6: the keys are derived again).
        let mut rotated = base.clone();
        if let Some(c) = rotated.cluster.as_mut() {
            c.secret = crate::Secret::new("another-secret-of-enough-length-1");
        }
        let d = diff(&base, &rotated);
        assert!(d.sections.iter().any(|s| s.section == Section::Cluster
            && s.action == SectionAction::Live
            && s.fields == ["cluster.secret"]));
        let mut restart = base.clone();
        if let Some(c) = restart.cluster.as_mut() {
            c.id = "b".into();
        }
        let d = diff(&base, &restart);
        assert!(d.sections.iter().any(|s| s.section == Section::Cluster
            && s.action == SectionAction::ProcessRestartRequired
            && s.fields == ["cluster.id"]));
        let mut gone = base.clone();
        gone.cluster = None;
        let d = diff(&base, &gone);
        assert!(
            d.sections
                .iter()
                .any(|s| s.fields == ["cluster"]
                    && s.action == SectionAction::ProcessRestartRequired)
        );
        assert!(diff(&base, &base).sections.is_empty());
    }
}
