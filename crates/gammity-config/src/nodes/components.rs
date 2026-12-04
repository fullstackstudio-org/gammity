//! The components a node can share, and what a node effectively shares of each (AD-N8).
//!
//! One table ([`COMPONENTS`]) maps the components the dashboard shows (Channels, Inputs,
//! Outputs, ...) to the config behind them: sections of the shared config and, for the
//! components that are a field of every shared stream, a [`StreamPart`]. [`effective_sync`]
//! reads the cluster section (cluster, groups, the node's own `sync`) and the shared
//! documents this node holds, and answers per component what the node takes, where that
//! comes from and, for lists, how many entries ("42 of 182 channels"). The API serves the
//! answer; the dashboard does not repeat the table. Read-only: nothing here changes a config,
//! and no value of a document appears in it, only counts and ids of groups.

use std::collections::BTreeSet;

use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

use crate::model::{Cluster, StreamPart};
use crate::shared::{self, CLUSTER_SCOPE, Docs, Part, Piece, Selector};

/// One component of the sharing table.
#[derive(Debug, Clone, Copy)]
pub struct Component {
    /// Stable id, the one the API and the dashboard use.
    pub id: &'static str,
    /// The name people read.
    pub label: &'static str,
    /// The shared sections it consists of.
    pub sections: &'static [&'static str],
    /// The field of every shared stream it stands for, when it is one.
    pub field: Option<StreamPart>,
}

/// The components, in the order the dashboard shows them (plan, "Per-component sharing").
pub const COMPONENTS: &[Component] = &[
    Component {
        id: "channels",
        label: "Channels",
        sections: &["streams", "multiplexes"],
        field: None,
    },
    Component {
        id: "inputs",
        label: "Inputs",
        sections: &[],
        field: Some(StreamPart::Inputs),
    },
    Component {
        id: "outputs",
        label: "Outputs",
        sections: &[],
        field: Some(StreamPart::Outputs),
    },
    Component {
        id: "transcoding",
        label: "Transcoding",
        sections: &["transcoders", "transcode_profiles"],
        field: Some(StreamPart::Transcode),
    },
    Component {
        id: "guide",
        label: "Guide",
        sections: &["epg"],
        field: Some(StreamPart::Epg),
    },
    Component {
        id: "recording",
        label: "Recording",
        sections: &[],
        field: Some(StreamPart::Dvr),
    },
    Component {
        id: "access",
        label: "Access",
        sections: &["auth", "users", "api_tokens"],
        field: None,
    },
    Component {
        id: "cas",
        label: "CAS and descrambling",
        sections: &["softcam", "cas", "descramble", "adapters"],
        field: None,
    },
    Component {
        id: "settings",
        label: "Settings",
        sections: &["settings", "monitoring", "logging", "ui", "rtmp"],
        field: None,
    },
    Component {
        id: "hooks",
        label: "Hooks",
        // Provisioning sources travel with the hook endpoints they ask (`source_discover`).
        sections: &["hooks", "provisioning"],
        field: None,
    },
    Component {
        id: "link",
        label: "Link rules",
        sections: &["link"],
        field: None,
    },
];

/// What the entries of a list section are called in a count.
fn noun(section: &str) -> &'static str {
    match section {
        "streams" => "channels",
        "multiplexes" => "multiplexes",
        "transcoders" => "transcoders",
        "transcode_profiles" => "profiles",
        "users" => "users",
        "api_tokens" => "API tokens",
        "softcam" => "softcams",
        "cas" => "CAS systems",
        "adapters" => "adapters",
        _ => "entries",
    }
}

/// What a node does with a component.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum SharingState {
    /// It takes all of what is shared.
    Shared,
    /// It takes part of it: a selection of the entries, or without some parts.
    Selection,
    /// It takes the shared streams but keeps this field of them for itself.
    Own,
    /// It takes none of it (or nothing is shared).
    Local,
}

/// Where the state of a component comes from.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum SourceKind {
    /// The cluster-wide `sync`.
    Cluster,
    /// A group the node is in (see `SharingSource::id`).
    Group,
    /// The node's own `sync`: an override.
    Node,
    /// Nobody shares it.
    None,
}

/// The origin of a [`SharingState`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct SharingSource {
    /// `cluster`, `group`, `node` or `none`.
    pub kind: SourceKind,
    /// The group id, for `group`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub id: Option<String>,
}

impl SharingSource {
    fn of(kind: SourceKind) -> Self {
        Self { kind, id: None }
    }
}

/// How many entries of a list the node takes.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct ComponentCount {
    /// The config section (`streams`).
    pub section: String,
    /// What the entries are called (`channels`).
    pub noun: String,
    /// Entries the node takes.
    pub taken: u32,
    /// Entries the shared document holds for it.
    pub total: u32,
}

/// The state and source a component would have without the node's own `sync`: what "Reset"
/// brings back.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct InheritedSharing {
    /// The inherited state.
    pub state: SharingState,
    /// Where it comes from (`cluster`, `group` or `none`).
    pub source: SharingSource,
}

/// What one node effectively shares of one component.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct ComponentState {
    /// The component id (`channels`, `inputs`, ...).
    pub id: String,
    /// The name people read.
    pub label: String,
    /// The shared config sections the component consists of (the one table, for the dashboard
    /// to write a node's `local` with).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub sections: Vec<String>,
    /// The field of every shared stream the component stands for, when it is one (what `own`
    /// lists).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub field: Option<StreamPart>,
    /// What the node does with it.
    pub state: SharingState,
    /// Where that comes from: the cluster, a group, or the node itself.
    pub source: SharingSource,
    /// The node's own `sync` changes this component (the dashboard offers Reset).
    pub overridden: bool,
    /// The state without the node's override.
    pub inherited: InheritedSharing,
    /// Counts per list section, when the shared documents are known.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub counts: Vec<ComponentCount>,
    /// One line for people ("42 of 182 channels").
    pub detail: String,
}

/// State and source of one component for one set of pieces.
struct Derived {
    state: SharingState,
    source: SharingSource,
}

/// The source of the pieces that make a component shared: a group when any of them comes
/// from one (a group's sync replaces the cluster's for the sections it names), else the
/// cluster, else nobody.
fn source_of(pieces: &[&Piece]) -> SharingSource {
    match pieces.iter().find(|p| p.scope != CLUSTER_SCOPE) {
        Some(p) => SharingSource {
            kind: SourceKind::Group,
            id: Some(p.scope.clone()),
        },
        None if pieces.is_empty() => SharingSource::of(SourceKind::None),
        None => SharingSource::of(SourceKind::Cluster),
    }
}

fn of_section<'a>(c: &Component, pieces: &'a [Piece]) -> Vec<&'a Piece> {
    pieces
        .iter()
        .filter(|p| c.sections.contains(&p.section))
        .collect()
}

fn stream_pieces(pieces: &[Piece]) -> Vec<&Piece> {
    pieces
        .iter()
        .filter(|p| p.section == "streams" && matches!(p.part, Part::Entries { .. }))
        .collect()
}

/// Whether the stream pieces keep `field` for the node.
fn keeps_own(streams: &[&Piece], field: StreamPart) -> bool {
    let key = field.fields()[0];
    streams
        .iter()
        .any(|p| p.local_fields.iter().any(|f| f == key))
}

/// The state of the section part of a component: `None` when nobody shares it.
fn section_state(base: &[&Piece], effective: &[&Piece]) -> Option<SharingState> {
    if base.is_empty() {
        return None;
    }
    if effective.is_empty() {
        return Some(SharingState::Local);
    }
    let every_list_empty = effective.iter().all(|p| {
        matches!(p.part, Part::Entries { .. }) && p.narrow.as_ref().is_some_and(Vec::is_empty)
    });
    if every_list_empty {
        return Some(SharingState::Local);
    }
    let narrowed = effective.iter().any(|p| p.narrow.is_some());
    let partial = effective.len() < base.len()
        || effective
            .iter()
            .any(|p| matches!(p.part, Part::Whole { .. }) && !p.local_fields.is_empty());
    Some(if narrowed || partial {
        SharingState::Selection
    } else {
        SharingState::Shared
    })
}

/// How much a node does with a component, most local first.
fn rank(state: SharingState) -> u8 {
    match state {
        SharingState::Local => 3,
        SharingState::Own => 2,
        SharingState::Selection => 1,
        SharingState::Shared => 0,
    }
}

/// State and source of `c` given the inherited and the effective pieces. A component nobody
/// shares is `local` with source `none`.
fn derive(c: &Component, base: &[Piece], effective: &[Piece], overridden: bool) -> Derived {
    let (base_sec, eff_sec) = (of_section(c, base), of_section(c, effective));
    let (base_streams, eff_streams) = (stream_pieces(base), stream_pieces(effective));
    let sec = section_state(&base_sec, &eff_sec);
    let field = c.field.and_then(|f| {
        if base_streams.is_empty() {
            None
        } else if eff_streams.is_empty() {
            Some(SharingState::Local)
        } else if keeps_own(&eff_streams, f) {
            Some(SharingState::Own)
        } else {
            Some(SharingState::Shared)
        }
    });
    let Some(state) = [sec, field].into_iter().flatten().max_by_key(|s| rank(*s)) else {
        return Derived {
            state: SharingState::Local,
            source: SharingSource::of(SourceKind::None),
        };
    };
    let mut contributing = base_sec;
    if field.is_some() {
        contributing.extend(base_streams);
    }
    Derived {
        state,
        source: if overridden {
            SharingSource::of(SourceKind::Node)
        } else {
            source_of(&contributing)
        },
    }
}

/// The counts of the list sections of `c`, from the shared documents.
fn counts_of(
    c: &Component,
    base: &[Piece],
    effective: &[Piece],
    docs: &Docs,
) -> Vec<ComponentCount> {
    let mut out = Vec::new();
    for section in c.sections.iter().filter(|s| shared::is_list(s)) {
        let (mut total, mut taken, mut known) = (0, 0, false);
        for p in base.iter().filter(|p| p.section == *section) {
            let Some((held, _)) = p.entry_counts(docs) else {
                continue;
            };
            known = true;
            total += held;
            taken += effective
                .iter()
                .find(|q| q.scope == p.scope && q.section == p.section && q.key() == p.key())
                .and_then(|q| q.entry_counts(docs))
                .map_or(0, |(_, t)| t);
        }
        if known && total > 0 {
            out.push(ComponentCount {
                section: (*section).to_owned(),
                noun: noun(section).to_owned(),
                taken,
                total,
            });
        }
    }
    out
}

/// "42 of 182 channels", or "all 182 channels".
fn counts_text(counts: &[ComponentCount]) -> String {
    counts
        .iter()
        .map(|c| {
            if c.taken == c.total {
                format!("all {} {}", c.total, c.noun)
            } else {
                format!("{} of {} {}", c.taken, c.total, c.noun)
            }
        })
        .collect::<Vec<_>>()
        .join(", ")
}

fn detail_of(state: SharingState, source: &SharingSource, counts: &[ComponentCount]) -> String {
    let counted = counts_text(counts);
    if !counted.is_empty() {
        return counted;
    }
    match (state, source.kind) {
        (SharingState::Local, SourceKind::None) => "not shared".to_owned(),
        (SharingState::Local, _) => "kept local on this node".to_owned(),
        (SharingState::Own, _) => "this node keeps its own".to_owned(),
        (SharingState::Selection, _) => "part of it is shared".to_owned(),
        (SharingState::Shared, _) => "shared".to_owned(),
    }
}

/// Whether the node's own `sync` is written for `c`: it keeps a section or part of it local,
/// narrows a list of it, or changes which stream fields it keeps.
fn node_overrides(
    c: &Component,
    spec: &crate::model::NodeSync,
    base: &[Piece],
    effective: &[Piece],
) -> bool {
    let local: BTreeSet<&str> = shared::local_selectors(spec)
        .unwrap_or_default()
        .iter()
        .map(Selector::section)
        .collect();
    if c.sections.iter().any(|s| local.contains(s)) {
        return true;
    }
    let narrows = |section: &str, sel: &Option<crate::model::NodeSelection>| {
        sel.is_some() && c.sections.contains(&section)
    };
    if narrows("streams", &spec.streams)
        || narrows("multiplexes", &spec.multiplexes)
        || narrows("transcoders", &spec.transcoders)
    {
        return true;
    }
    match c.field {
        Some(f) if spec.own.is_some() => {
            keeps_own(&stream_pieces(base), f) != keeps_own(&stream_pieces(effective), f)
        }
        _ => false,
    }
}

/// What node `node` effectively shares of every component: per component its state and
/// source (cluster, group or the node's own override), what it would be without the override
/// and, for lists, the counts from `docs` (the shared documents this node holds; `None`
/// before there are any). The errors are those of [`shared::node_pieces`].
pub fn effective_sync(
    cluster: &Cluster,
    node: &str,
    docs: Option<&Docs>,
) -> Result<Vec<ComponentState>, Vec<String>> {
    let effective = shared::node_pieces(cluster, node)?;
    let mut bare = cluster.clone();
    for n in &mut bare.nodes {
        if n.id == node {
            n.sync = None;
        }
    }
    let inherited = shared::node_pieces(&bare, node)?;
    let spec = cluster.node(node).and_then(|n| n.sync.as_ref());
    Ok(COMPONENTS
        .iter()
        .map(|c| {
            let before = derive(c, &inherited, &inherited, false);
            // An override of something nobody shares changes nothing.
            let overridden = before.source.kind != SourceKind::None
                && spec.is_some_and(|s| node_overrides(c, s, &inherited, &effective));
            let now = derive(c, &inherited, &effective, overridden);
            let counts = docs.map_or_else(Vec::new, |d| counts_of(c, &inherited, &effective, d));
            ComponentState {
                id: c.id.to_owned(),
                label: c.label.to_owned(),
                sections: c.sections.iter().map(|s| (*s).to_owned()).collect(),
                field: c.field,
                detail: detail_of(now.state, &now.source, &counts),
                state: now.state,
                source: now.source,
                overridden,
                inherited: InheritedSharing {
                    state: before.state,
                    source: before.source,
                },
                counts,
            }
        })
        .collect())
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::needless_pass_by_value)]
mod tests {
    use super::*;
    use serde_json::json;

    /// A cluster of `a` (controller) and `b`; `extra` is merged into the cluster section.
    fn cluster(extra: serde_json::Value) -> Cluster {
        let mut section = json!({
            "id": "a", "secret": "test-cluster-secret-0123456789abcdef",
            "allow_plaintext": true,
            "nodes": [
                { "id": "a", "url": "http://127.0.0.1:1", "roles": ["controller"] },
                { "id": "b", "url": "http://127.0.0.1:2" } ],
        });
        for (k, v) in extra.as_object().unwrap() {
            section[k] = v.clone();
        }
        crate::parse_str(&json!({ "version": 1, "cluster": section }).to_string())
            .unwrap()
            .cluster
            .unwrap()
    }

    fn get<'a>(states: &'a [ComponentState], id: &str) -> &'a ComponentState {
        states.iter().find(|s| s.id == id).unwrap()
    }

    fn docs(count: usize) -> Docs {
        let streams: Vec<_> = (0..count)
            .map(|i| {
                json!({ "id": format!("s{i}"), "tags": [if i % 4 == 0 { "news" } else { "film" }],
                    "inputs": [] })
            })
            .collect();
        let mut docs = Docs::new();
        docs.entry(CLUSTER_SCOPE.to_owned())
            .or_default()
            .insert("streams".to_owned(), json!(streams));
        docs
    }

    #[test]
    fn a_component_state_carries_its_sections_and_field() {
        let states = effective_sync(&cluster(json!({})), "b", None).unwrap();
        let channels = get(&states, "channels");
        assert_eq!(channels.sections, ["streams", "multiplexes"]);
        assert_eq!(channels.field, None);
        assert_eq!(get(&states, "inputs").field, Some(StreamPart::Inputs));
        let transcoding = get(&states, "transcoding");
        assert_eq!(transcoding.sections, ["transcoders", "transcode_profiles"]);
        assert_eq!(transcoding.field, Some(StreamPart::Transcode));
    }

    #[test]
    fn every_shareable_section_belongs_to_a_component() {
        for section in shared::sections() {
            assert!(
                COMPONENTS.iter().any(|c| c.sections.contains(&section)),
                "{section} is in no component"
            );
        }
        for c in COMPONENTS {
            for s in c.sections {
                assert!(shared::sections().any(|x| x == *s), "{s} is not shareable");
            }
        }
        let ids: BTreeSet<_> = COMPONENTS.iter().map(|c| c.id).collect();
        assert_eq!(ids.len(), COMPONENTS.len());
    }

    #[test]
    fn nothing_shared_is_local_with_no_source() {
        let c = cluster(json!({}));
        let states = effective_sync(&c, "b", None).unwrap();
        assert_eq!(states.len(), COMPONENTS.len());
        for s in &states {
            assert_eq!(s.state, SharingState::Local, "{}", s.id);
            assert_eq!(s.source.kind, SourceKind::None);
            assert!(!s.overridden);
            assert_eq!(s.detail, "not shared");
        }
    }

    #[test]
    fn the_cluster_is_the_default_source() {
        let c = cluster(json!({ "sync": { "share": ["streams", "users"] } }));
        let states = effective_sync(&c, "b", Some(&docs(8))).unwrap();
        let ch = get(&states, "channels");
        assert_eq!(ch.state, SharingState::Shared);
        assert_eq!(ch.source.kind, SourceKind::Cluster);
        assert!(!ch.overridden);
        assert_eq!(ch.detail, "all 8 channels");
        assert_eq!(get(&states, "access").source.kind, SourceKind::Cluster);
        // The field of a shared stream is shared with it.
        assert_eq!(get(&states, "inputs").state, SharingState::Shared);
        assert_eq!(get(&states, "guide").state, SharingState::Shared);
        // What is not named stays local.
        assert_eq!(get(&states, "cas").state, SharingState::Local);
    }

    #[test]
    fn a_group_replaces_the_cluster_for_its_sections() {
        let c = cluster(json!({
            "sync": { "share": ["streams", "users"] },
            "groups": [ { "id": "edge", "nodes": ["b"], "sync": { "share": ["users"] } } ],
        }));
        let states = effective_sync(&c, "b", None).unwrap();
        let access = get(&states, "access");
        assert_eq!(access.source.kind, SourceKind::Group);
        assert_eq!(access.source.id.as_deref(), Some("edge"));
        assert_eq!(get(&states, "channels").source.kind, SourceKind::Cluster);
        // A node outside the group keeps the cluster as the source.
        let other = effective_sync(&c, "a", None).unwrap();
        assert_eq!(get(&other, "access").source.kind, SourceKind::Cluster);
    }

    #[test]
    fn a_node_selection_is_an_override_with_counts() {
        let mut c = cluster(json!({ "sync": { "share": ["streams"] } }));
        c.nodes[1].sync =
            Some(serde_json::from_value(json!({ "streams": { "tags": ["news"] } })).unwrap());
        let states = effective_sync(&c, "b", Some(&docs(8))).unwrap();
        let ch = get(&states, "channels");
        assert_eq!(ch.state, SharingState::Selection);
        assert_eq!(ch.source.kind, SourceKind::Node);
        assert!(ch.overridden);
        assert_eq!(ch.counts.len(), 1);
        assert_eq!((ch.counts[0].taken, ch.counts[0].total), (2, 8));
        assert_eq!(ch.detail, "2 of 8 channels");
        // What Reset brings back.
        assert_eq!(ch.inherited.state, SharingState::Shared);
        assert_eq!(ch.inherited.source.kind, SourceKind::Cluster);
        // A node without a policy is unaffected.
        let a = effective_sync(&c, "a", Some(&docs(8))).unwrap();
        assert_eq!(get(&a, "channels").detail, "all 8 channels");
    }

    #[test]
    fn none_and_local_are_local_on_the_node() {
        let mut c = cluster(json!({ "sync": { "share": ["streams", "users"] } }));
        c.nodes[1].sync =
            Some(serde_json::from_value(json!({ "streams": "none", "local": ["users"] })).unwrap());
        let states = effective_sync(&c, "b", Some(&docs(8))).unwrap();
        let ch = get(&states, "channels");
        assert_eq!(
            (ch.state, ch.source.kind),
            (SharingState::Local, SourceKind::Node)
        );
        assert_eq!(ch.detail, "0 of 8 channels");
        let access = get(&states, "access");
        assert_eq!(access.state, SharingState::Local);
        assert!(access.overridden);
        assert_eq!(access.detail, "kept local on this node");
    }

    #[test]
    fn own_fields_come_from_the_cluster_or_the_node() {
        let mut c = cluster(json!({ "sync": { "share": ["streams"], "own": ["outputs"] } }));
        let states = effective_sync(&c, "b", None).unwrap();
        let outputs = get(&states, "outputs");
        assert_eq!(outputs.state, SharingState::Own);
        assert_eq!(outputs.source.kind, SourceKind::Cluster);
        assert!(!outputs.overridden);
        assert_eq!(get(&states, "inputs").state, SharingState::Shared);
        // The node keeps inputs instead of outputs.
        c.nodes[1].sync = Some(serde_json::from_value(json!({ "own": ["inputs"] })).unwrap());
        let states = effective_sync(&c, "b", None).unwrap();
        let inputs = get(&states, "inputs");
        assert_eq!(
            (inputs.state, inputs.source.kind),
            (SharingState::Own, SourceKind::Node)
        );
        assert!(inputs.overridden);
        assert_eq!(inputs.inherited.state, SharingState::Shared);
        let outputs = get(&states, "outputs");
        assert_eq!(outputs.state, SharingState::Shared);
        assert!(outputs.overridden);
        assert_eq!(outputs.inherited.state, SharingState::Own);
        // An empty list keeps nothing: every field follows the document.
        c.nodes[1].sync = Some(serde_json::from_value(json!({ "own": [] })).unwrap());
        let states = effective_sync(&c, "b", None).unwrap();
        assert_eq!(get(&states, "outputs").state, SharingState::Shared);
    }

    #[test]
    fn reset_brings_the_inherited_value_back() {
        let mut c = cluster(json!({
            "sync": { "share": ["streams", "users"] },
            "groups": [ { "id": "edge", "nodes": ["b"], "sync": { "share": ["users"] } } ],
        }));
        let before = effective_sync(&c, "b", Some(&docs(8))).unwrap();
        c.nodes[1].sync = Some(
            serde_json::from_value(
                json!({ "streams": { "ids": ["s1"] }, "local": ["users"], "own": ["dvr"] }),
            )
            .unwrap(),
        );
        let overridden = effective_sync(&c, "b", Some(&docs(8))).unwrap();
        for id in ["channels", "access", "recording"] {
            let s = get(&overridden, id);
            assert!(s.overridden, "{id}");
            assert_eq!(s.source.kind, SourceKind::Node, "{id}");
            // `inherited` is what the other states were before.
            let was = get(&before, id);
            assert_eq!(
                (s.inherited.state, &s.inherited.source),
                (was.state, &was.source)
            );
        }
        // Removing the node's sync is the reset.
        c.nodes[1].sync = None;
        let after = effective_sync(&c, "b", Some(&docs(8))).unwrap();
        assert_eq!(after, before);
        assert!(after.iter().all(|s| !s.overridden));
        assert_eq!(get(&after, "access").source.id.as_deref(), Some("edge"));
    }

    #[test]
    fn an_override_of_something_unshared_changes_nothing() {
        let mut c = cluster(json!({ "sync": { "share": ["users"] } }));
        c.nodes[1].sync =
            Some(serde_json::from_value(json!({ "streams": "none", "local": ["epg"] })).unwrap());
        let states = effective_sync(&c, "b", None).unwrap();
        assert!(states.iter().all(|s| !s.overridden));
        assert_eq!(get(&states, "channels").source.kind, SourceKind::None);
    }

    #[test]
    fn a_part_kept_local_makes_a_selection() {
        let mut c = cluster(
            json!({ "sync": { "share": ["settings.failover", "settings.config_history"] } }),
        );
        c.nodes[1].sync =
            Some(serde_json::from_value(json!({ "local": ["settings.failover"] })).unwrap());
        let states = effective_sync(&c, "b", None).unwrap();
        let s = get(&states, "settings");
        assert_eq!(s.state, SharingState::Selection);
        assert!(s.overridden);
        assert_eq!(s.detail, "part of it is shared");
    }

    #[test]
    fn a_conflict_between_groups_is_an_error() {
        let c = cluster(json!({
            "groups": [
                { "id": "g1", "nodes": ["b"], "sync": { "share": ["users"] } },
                { "id": "g2", "nodes": ["b"], "sync": { "share": ["users"] } } ],
        }));
        assert!(effective_sync(&c, "b", None).is_err());
    }

    #[test]
    fn the_answer_carries_no_values() {
        let c = cluster(json!({ "sync": { "share": ["streams", "users", "auth"] } }));
        let mut d = docs(3);
        d.get_mut(CLUSTER_SCOPE).unwrap().insert(
            "auth".to_owned(),
            json!({ "password": "hunter2-super-secret" }),
        );
        let states = effective_sync(&c, "b", Some(&d)).unwrap();
        let text = serde_json::to_string(&states).unwrap();
        assert!(!text.contains("hunter2"), "{text}");
        assert!(!text.contains("s0"), "{text}");
    }
}
