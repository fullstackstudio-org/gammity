//! Shared configuration through the controller (AD-55 as amended, task 15.3): which parts of
//! a node's config are shared, and the two pure functions between a config and the shared
//! documents.
//!
//! - `cluster.sync` (every node) and `cluster.groups[].sync` (the members of a group) list
//!   the shared parts as selectors ([`Selector`]): a section (`"auth"`), a part of a section
//!   (`"epg.sources"`, `"settings.failover"`), entries of a list (`"streams:tag=news"`,
//!   `"streams:id=npo-*"`), `"<section>:none"` or `"defaults"` (which includes `link.mirrors`). `exclude` keeps parts of what
//!   is shared local. Everything not listed stays local.
//! - Per node the selectors become [`Piece`]s ([`node_pieces`]): the cluster-wide pieces,
//!   except for the sections one of the node's groups names; for those the pieces of its
//!   groups. Two groups of one node that share the same part are a conflict (an error).
//! - The shared documents ([`Docs`]) hold one value per scope (`"*"` for the cluster-wide
//!   selectors, else the group id) and piece. [`extract`] reads the pieces out of a config;
//!   [`overlay`] writes the documents and the [`Manifest`] (the `sync` and `groups` of the
//!   controller's cluster section) into a node's own config. Both are pure.
//! - A piece that a document lacks changes nothing: a part that becomes shared keeps the
//!   node's value until the controller distributes one, and a part that stops being shared
//!   keeps the value the node last received.
//!
//! The functions work on the canonical JSON of the config (secrets as they are in the file,
//! never the `***` placeholder of the API), so a secret travels in a document exactly as it
//! is stored.

use std::collections::{BTreeMap, BTreeSet};
use std::sync::OnceLock;

use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};

use crate::model::{
    Cluster, ClusterGroup, ClusterSync, Config, NodeDvr, NodeSelection, NodeSync, NodeTranscoding,
    StreamPart,
};

/// The scope of the cluster-wide selectors (`cluster.sync`).
pub const CLUSTER_SCOPE: &str = "*";

/// What a shared section is like.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Kind {
    /// A JSON object: shared whole or by key.
    Object,
    /// A list of entries with a key field: shared whole or by entries.
    List {
        /// The field that names an entry.
        key: &'static str,
        /// Whether entries have `tags`.
        tags: bool,
    },
    /// A single value (`descramble`).
    Value,
    /// An object that can only be shared by key (`settings`, `link`).
    PartsOnly,
}

/// The sections that can be shared. `version`, `$schema`, `http` and `cluster` never are.
const SECTIONS: &[(&str, Kind)] = &[
    ("settings", Kind::PartsOnly),
    ("auth", Kind::Object),
    (
        "users",
        Kind::List {
            key: "name",
            tags: false,
        },
    ),
    (
        "api_tokens",
        Kind::List {
            key: "name",
            tags: false,
        },
    ),
    ("logging", Kind::Object),
    ("epg", Kind::Object),
    ("monitoring", Kind::Object),
    ("hooks", Kind::Object),
    ("provisioning", Kind::Object),
    (
        "streams",
        Kind::List {
            key: "id",
            tags: true,
        },
    ),
    (
        "adapters",
        Kind::List {
            key: "id",
            tags: false,
        },
    ),
    (
        "softcam",
        Kind::List {
            key: "id",
            tags: false,
        },
    ),
    (
        "cas",
        Kind::List {
            key: "id",
            tags: false,
        },
    ),
    ("descramble", Kind::Value),
    (
        "multiplexes",
        Kind::List {
            key: "id",
            tags: true,
        },
    ),
    ("ui", Kind::Object),
    ("rtmp", Kind::Object),
    (
        "transcoders",
        Kind::List {
            key: "id",
            tags: false,
        },
    ),
    (
        "transcode_profiles",
        Kind::List {
            key: "id",
            tags: false,
        },
    ),
    ("link", Kind::PartsOnly),
];

/// What `"defaults"` stands for (AD-55).
const DEFAULTS: &[&str] = &[
    "auth",
    "users",
    "api_tokens",
    "epg",
    "monitoring",
    "streams",
    "multiplexes",
    "transcoders",
    "transcode_profiles",
    "softcam",
    "cas",
];

/// The parts of a `PartsOnly` section that `"defaults"` also stands for: the mirror rules
/// (AD-72 point 8; a rule says by itself which nodes apply it).
/// The SRT mode and passphrase of the link are set once for the whole cluster.
const DEFAULT_PARTS: &[(&str, &str)] = &[
    ("link", "mirrors"),
    ("link", "srt"),
    ("link", "srt_passphrase"),
];

/// The keys of `link` that may be shared: the rest (peers, upstreams, the SRT port) are a
/// node's own trust relations.
const LINK_SHARED: &[&str] = &["mirrors", "srt", "srt_passphrase"];

/// Keys of a section that stay local whatever is shared (`settings.data_dir`), and the only
/// key of `link` that may be shared (AD-72: `link.mirrors`; the peers, upstreams and SRT port
/// are a node's own trust relations).
const LOCAL_ONLY: &[(&str, &str)] = &[
    ("settings", "data_dir"),
    ("settings", "config_writable"),
    // The file-only switch for hook scripts (AD-H2): a node's own decision, never shared.
    ("settings", "hook_scripts"),
];

/// Every section that can be shared, in the order of the table.
pub fn sections() -> impl Iterator<Item = &'static str> {
    SECTIONS.iter().map(|(s, _)| *s)
}

/// Whether `section` is a list of entries (`streams`, `users`, ...): the sections a node can
/// take a number of entries of.
#[must_use]
pub fn is_list(section: &str) -> bool {
    matches!(kind_of(section), Some((_, Kind::List { .. })))
}

fn kind_of(section: &str) -> Option<(&'static str, Kind)> {
    SECTIONS.iter().find(|(s, _)| *s == section).copied()
}

/// How entries of a list are chosen.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord)]
pub enum EntryMatch {
    /// Entries with this tag.
    Tag(String),
    /// Entries whose id matches this pattern (`*` matches any run of characters).
    Id(String),
    /// Entries with this `category` (streams; only in a node's selection).
    Category(String),
}

impl EntryMatch {
    fn text(&self) -> String {
        match self {
            Self::Tag(t) => format!("tag={t}"),
            Self::Id(p) => format!("id={p}"),
            Self::Category(c) => format!("category={c}"),
        }
    }

    /// Whether `entry` (a list entry whose key field is `key`) is chosen.
    fn matches(&self, entry: &Value, key: &str) -> bool {
        match self {
            Self::Tag(tag) => entry
                .get("tags")
                .and_then(Value::as_array)
                .is_some_and(|tags| tags.iter().any(|t| t.as_str() == Some(tag))),
            Self::Id(pattern) => entry
                .get(key)
                .and_then(Value::as_str)
                .is_some_and(|id| glob(pattern, id)),
            Self::Category(category) => {
                entry.get("category").and_then(Value::as_str) == Some(category.as_str())
            }
        }
    }
}

/// `*` matches any run of characters; everything else itself.
fn glob(pattern: &str, text: &str) -> bool {
    let parts: Vec<&str> = pattern.split('*').collect();
    if parts.len() == 1 {
        return pattern == text;
    }
    let (first, last) = (parts[0], parts[parts.len() - 1]);
    if !text.starts_with(first) || text.len() < first.len() + last.len() || !text.ends_with(last) {
        return false;
    }
    let mut rest = &text[first.len()..text.len() - last.len()];
    for part in &parts[1..parts.len() - 1] {
        match rest.find(part) {
            Some(at) => rest = &rest[at + part.len()..],
            None => return false,
        }
    }
    true
}

/// One parsed selector.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Selector {
    /// A whole section.
    Section(&'static str),
    /// One key of an object section.
    Part(&'static str, String),
    /// Entries of a list section.
    Entries(&'static str, EntryMatch),
    /// The section stays local.
    None(&'static str),
}

impl Selector {
    /// The section it is about.
    #[must_use]
    pub fn section(&self) -> &'static str {
        match self {
            Self::Section(s) | Self::Part(s, _) | Self::Entries(s, _) | Self::None(s) => s,
        }
    }

    /// Parses one selector; `"defaults"` gives several.
    pub fn parse(text: &str) -> Result<Vec<Self>, String> {
        let text = text.trim();
        if text == "defaults" {
            return Ok(DEFAULTS
                .iter()
                .filter_map(|s| kind_of(s).map(|(s, _)| Self::Section(s)))
                .chain(
                    DEFAULT_PARTS.iter().filter_map(|(s, k)| {
                        kind_of(s).map(|(s, _)| Self::Part(s, (*k).to_owned()))
                    }),
                )
                .collect());
        }
        if let Some((section, rest)) = text.split_once(':') {
            let (section, kind) = known_section(section)?;
            if rest == "none" {
                return Ok(vec![Self::None(section)]);
            }
            let Kind::List { tags, .. } = kind else {
                return Err(format!(
                    "\"{text}\": only lists (streams, adapters, ...) can be shared by entries"
                ));
            };
            let m = match rest.split_once('=') {
                Some(("tag", tag)) if !tag.is_empty() => {
                    if !tags {
                        return Err(format!("\"{text}\": the entries of {section} have no tags"));
                    }
                    EntryMatch::Tag(tag.to_owned())
                }
                Some(("id", pattern)) if !pattern.is_empty() => EntryMatch::Id(pattern.to_owned()),
                _ => {
                    return Err(format!(
                        "\"{text}\": use {section}:tag=<tag>, {section}:id=<pattern> or {section}:none"
                    ));
                }
            };
            return Ok(vec![Self::Entries(section, m)]);
        }
        if let Some((section, key)) = text.split_once('.') {
            let (section, kind) = known_section(section)?;
            if !matches!(kind, Kind::Object | Kind::PartsOnly) {
                return Err(format!(
                    "\"{text}\": {section} is not an object; share it whole or by entries"
                ));
            }
            if LOCAL_ONLY.contains(&(section, key)) {
                return Err(format!("\"{text}\" is always local to a node"));
            }
            if section == "link" && !LINK_SHARED.contains(&key) {
                return Err(format!(
                    "\"{text}\": of link only link.mirrors, link.srt and link.srt_passphrase can be shared; peers, upstreams and the SRT port are a node's own"
                ));
            }
            if !object_fields(section).is_some_and(|f| f.contains(key)) {
                return Err(format!("\"{text}\": {section} has no key \"{key}\""));
            }
            return Ok(vec![Self::Part(section, key.to_owned())]);
        }
        let (section, kind) = known_section(text)?;
        if kind == Kind::PartsOnly {
            return Err(format!(
                "\"{text}\" can only be shared in parts, for example \"{text}.{}\"",
                if section == "link" {
                    "mirrors"
                } else {
                    "failover"
                }
            ));
        }
        Ok(vec![Self::Section(section)])
    }
}

fn known_section(name: &str) -> Result<(&'static str, Kind), String> {
    kind_of(name).ok_or_else(|| {
        let names: Vec<&str> = SECTIONS.iter().map(|(s, _)| *s).collect();
        format!(
            "\"{name}\" is not a section that can be shared; use one of {}, or \"defaults\"",
            names.join(", ")
        )
    })
}

/// The keys of an object section, from the JSON schema of the config.
fn object_fields(section: &str) -> Option<&'static BTreeSet<String>> {
    static FIELDS: OnceLock<BTreeMap<String, BTreeSet<String>>> = OnceLock::new();
    FIELDS
        .get_or_init(|| {
            let schema = crate::schema::json_schema();
            let defs = schema.get("$defs").cloned().unwrap_or(Value::Null);
            let mut out = BTreeMap::new();
            for (name, kind) in SECTIONS {
                if !matches!(kind, Kind::Object | Kind::PartsOnly) {
                    continue;
                }
                let Some(prop) = schema.pointer(&format!("/properties/{name}")) else {
                    continue;
                };
                let target = resolve(prop, &defs);
                let keys = target
                    .get("properties")
                    .and_then(Value::as_object)
                    .map(|m| m.keys().cloned().collect())
                    .unwrap_or_default();
                out.insert((*name).to_owned(), keys);
            }
            out
        })
        .get(section)
}

/// Follows a `$ref` (also inside `allOf`/`anyOf`) to the definition it names.
fn resolve<'a>(schema: &'a Value, defs: &'a Value) -> &'a Value {
    if let Some(r) = schema.get("$ref").and_then(Value::as_str)
        && let Some(name) = r.rsplit('/').next()
        && let Some(def) = defs.get(name)
    {
        return resolve(def, defs);
    }
    for key in ["allOf", "anyOf", "oneOf"] {
        if let Some(list) = schema.get(key).and_then(Value::as_array) {
            for item in list {
                let r = resolve(item, defs);
                if r.get("properties").is_some() {
                    return r;
                }
            }
        }
    }
    schema
}

/// What a piece takes of its section.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Part {
    /// The whole object or value, without the `except` keys.
    Whole {
        /// Keys of an object section that stay local.
        except: Vec<String>,
    },
    /// One key of an object section.
    Key(String),
    /// Entries of a list: those `only` chooses (all when `None`), without those any of
    /// `except` chooses.
    Entries {
        /// Which entries; all when `None`.
        only: Option<EntryMatch>,
        /// Entries that stay local.
        except: Vec<EntryMatch>,
    },
}

/// One shared part of a node's config, with the scope whose document holds it.
///
/// `narrow` and `local_fields` are what the node itself takes less of it (its `sync`, and
/// the `own` of its cluster or group, AD-N8): they are not part of the [`Piece::key`], so a
/// narrowed piece reads and writes the same document as everyone else.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Piece {
    /// [`CLUSTER_SCOPE`] or a group id.
    pub scope: String,
    /// The section.
    pub section: &'static str,
    /// What of it.
    pub part: Part,
    /// For entries: which of the entries the piece holds this node takes (those that match
    /// any; none when empty). `None`: every entry.
    pub narrow: Option<Vec<EntryMatch>>,
    /// Fields of each entry (entries) or keys of the object (a whole section) that this node
    /// keeps for itself.
    pub local_fields: Vec<String>,
}

impl Piece {
    /// The key of the piece in its scope's document, for example `streams:tag=news` or
    /// `epg!sources`.
    #[must_use]
    pub fn key(&self) -> String {
        match &self.part {
            Part::Whole { except } => {
                let mut k = self.section.to_owned();
                for e in except {
                    k.push('!');
                    k.push_str(e);
                }
                k
            }
            Part::Key(key) => format!("{}.{key}", self.section),
            Part::Entries { only, except } => {
                let mut k = self.section.to_owned();
                if let Some(m) = only {
                    k.push(':');
                    k.push_str(&m.text());
                }
                for e in except {
                    k.push('!');
                    k.push_str(&e.text());
                }
                k
            }
        }
    }

    /// The key field of the entries (list sections).
    fn entry_key(&self) -> &'static str {
        match kind_of(self.section) {
            Some((_, Kind::List { key, .. })) => key,
            _ => "id",
        }
    }

    /// How many entries the document of this piece holds and how many of them this node takes
    /// (its `narrow`). `None` for a piece that is not a list of entries or has no document yet.
    #[must_use]
    pub fn entry_counts(&self, docs: &Docs) -> Option<(u32, u32)> {
        if !matches!(self.part, Part::Entries { .. }) {
            return None;
        }
        let entries = docs.get(&self.scope)?.get(&self.key())?.as_array()?;
        let held = entries.iter().filter(|e| self.holds(e)).count();
        let taken = entries.iter().filter(|e| self.takes(e)).count();
        Some((u32::try_from(held).ok()?, u32::try_from(taken).ok()?))
    }

    /// Whether the node takes less of the piece than its document holds.
    #[must_use]
    pub fn has_policy(&self) -> bool {
        self.narrow.is_some() || !self.local_fields.is_empty()
    }

    /// Whether this node takes the entry (its selection), given that the piece holds it.
    fn accepts(&self, entry: &Value) -> bool {
        let key = self.entry_key();
        self.narrow
            .as_ref()
            .is_none_or(|n| n.iter().any(|m| m.matches(entry, key)))
    }

    /// Whether the piece holds an entry and this node takes it.
    fn takes(&self, entry: &Value) -> bool {
        self.holds(entry) && self.accepts(entry)
    }

    /// `value` (an entry or a whole section) without the fields this node keeps for itself.
    fn masked(&self, value: &Value) -> Value {
        match value {
            Value::Object(map) if !self.local_fields.is_empty() => {
                let mut map = map.clone();
                for f in &self.local_fields {
                    map.shift_remove(f);
                }
                Value::Object(map)
            }
            other => other.clone(),
        }
    }

    /// Whether a list entry belongs to this piece (in the document, whatever this node
    /// takes of it).
    fn holds(&self, entry: &Value) -> bool {
        let key = self.entry_key();
        match &self.part {
            Part::Entries { only, except } => {
                only.as_ref().is_none_or(|m| m.matches(entry, key))
                    && !except.iter().any(|m| m.matches(entry, key))
            }
            _ => false,
        }
    }

    /// A short description for people.
    #[must_use]
    pub fn describe(&self) -> String {
        let scope = if self.scope == CLUSTER_SCOPE {
            "the cluster".to_owned()
        } else {
            format!("group {}", self.scope)
        };
        format!("{} (shared by {scope})", self.key())
    }
}

/// The pieces of one `sync` and the sections it names (also with `:none`).
fn spec_pieces(
    scope: &str,
    spec: &ClusterSync,
) -> Result<(Vec<Piece>, BTreeSet<&'static str>), Vec<String>> {
    let mut errors = Vec::new();
    let mut pieces: Vec<Piece> = Vec::new();
    let mut named: BTreeSet<&'static str> = BTreeSet::new();
    let mut none: BTreeSet<&'static str> = BTreeSet::new();
    for text in &spec.share {
        let selectors = match Selector::parse(text) {
            Ok(s) => s,
            Err(e) => {
                errors.push(e);
                continue;
            }
        };
        for selector in selectors {
            let section = selector.section();
            named.insert(section);
            let part = match selector {
                Selector::None(_) => {
                    none.insert(section);
                    continue;
                }
                Selector::Section(_) => match kind_of(section) {
                    Some((_, Kind::List { .. })) => Part::Entries {
                        only: None,
                        except: Vec::new(),
                    },
                    _ => Part::Whole { except: Vec::new() },
                },
                Selector::Part(_, key) => Part::Key(key),
                Selector::Entries(_, m) => Part::Entries {
                    only: Some(m),
                    except: Vec::new(),
                },
            };
            let piece = Piece {
                scope: scope.to_owned(),
                section,
                part,
                narrow: None,
                local_fields: Vec::new(),
            };
            if let Some(clash) = pieces
                .iter()
                .find(|p| p.section == section && overlaps(&p.part, &piece.part))
            {
                errors.push(format!(
                    "\"{text}\" overlaps \"{}\" in the same list",
                    clash.key()
                ));
                continue;
            }
            pieces.push(piece);
        }
    }
    for section in &none {
        if pieces.iter().any(|p| p.section == *section) {
            errors.push(format!(
                "\"{section}:none\" and a shared part of {section} in the same list"
            ));
        }
    }
    for text in &spec.exclude {
        let selectors = match Selector::parse(text) {
            Ok(s) => s,
            Err(e) => {
                errors.push(format!("exclude: {e}"));
                continue;
            }
        };
        for selector in selectors {
            match selector {
                Selector::Part(section, key) => {
                    match pieces
                        .iter_mut()
                        .find(|p| p.section == section && matches!(p.part, Part::Whole { .. }))
                    {
                        Some(Piece {
                            part: Part::Whole { except },
                            ..
                        }) => {
                            if !except.contains(&key) {
                                except.push(key);
                            }
                        }
                        _ => errors.push(format!(
                            "exclude \"{text}\": {section} is not shared whole in this list"
                        )),
                    }
                }
                Selector::Entries(section, m) => {
                    let mut found = false;
                    for p in pieces.iter_mut().filter(|p| p.section == section) {
                        if let Part::Entries { except, .. } = &mut p.part {
                            found = true;
                            if !except.contains(&m) {
                                except.push(m.clone());
                            }
                        }
                    }
                    if !found {
                        errors.push(format!(
                            "exclude \"{text}\": no entries of {section} are shared in this list"
                        ));
                    }
                }
                Selector::Section(_) | Selector::None(_) => errors.push(format!(
                    "exclude \"{text}\": exclude a part (\"epg.sources\") or entries (\"streams:tag=local\")"
                )),
            }
        }
    }
    for p in &mut pieces {
        match &mut p.part {
            Part::Whole { except } => except.sort(),
            Part::Entries { except, .. } => except.sort(),
            Part::Key(_) => {}
        }
    }
    if errors.is_empty() {
        Ok((pieces, named))
    } else {
        Err(errors)
    }
}

/// Whether two parts of one section can name the same value: a whole section overlaps
/// everything, a key the same key, entries by tag or id never statically (an entry that two
/// pieces choose is found when a document is applied).
fn overlaps(a: &Part, b: &Part) -> bool {
    match (a, b) {
        (Part::Whole { .. }, _) | (_, Part::Whole { .. }) => true,
        (Part::Key(x), Part::Key(y)) => x == y,
        (Part::Entries { only: None, .. }, Part::Entries { .. })
        | (Part::Entries { .. }, Part::Entries { only: None, .. }) => true,
        (Part::Entries { only: Some(x), .. }, Part::Entries { only: Some(y), .. }) => x == y,
        _ => false,
    }
}

/// The selectors of one `sync`, checked: the messages of what is wrong.
pub fn check_sync(spec: &ClusterSync) -> Vec<String> {
    spec_pieces(CLUSTER_SCOPE, spec).err().unwrap_or_default()
}

/// The pieces of node `node`: the cluster-wide ones except for the sections one of its groups
/// names, and the pieces of its groups, then narrowed by what the node itself takes (its
/// `sync`, and the `own` of the cluster or group a piece comes from; see [`narrow_pieces`]).
/// An error names a conflict between two of its groups (or a `sync` that does not parse).
pub fn node_pieces(cluster: &Cluster, node: &str) -> Result<Vec<Piece>, Vec<String>> {
    let mut pieces = inherited_pieces(cluster, node)?;
    narrow_pieces(cluster, node, &mut pieces).map_err(|e| {
        e.into_iter()
            .map(|m| format!("node {node}: {m}"))
            .collect::<Vec<_>>()
    })?;
    Ok(pieces)
}

/// The fields of a stream that `parts` stand for, sorted.
fn stream_fields(parts: &[StreamPart]) -> Vec<String> {
    let set: BTreeSet<&str> = parts
        .iter()
        .flat_map(|p| p.fields().iter().copied())
        .collect();
    set.into_iter().map(str::to_owned).collect()
}

/// The matches of a node's selection (empty: none).
fn selection(sel: &NodeSelection) -> Vec<EntryMatch> {
    match sel {
        NodeSelection::None(_) => Vec::new(),
        NodeSelection::Selector(s) => s
            .ids
            .iter()
            .map(|i| EntryMatch::Id(i.clone()))
            .chain(s.categories.iter().map(|c| EntryMatch::Category(c.clone())))
            .chain(s.tags.iter().map(|t| EntryMatch::Tag(t.clone())))
            .collect(),
    }
}

/// The `local` selectors of a node's `sync`, parsed: errors for those that are not a section
/// or a part of one.
pub fn local_selectors(spec: &NodeSync) -> Result<Vec<Selector>, Vec<String>> {
    let mut out = Vec::new();
    let mut errors = Vec::new();
    for text in &spec.local {
        match Selector::parse(text) {
            Ok(selectors) => {
                for s in selectors {
                    match s {
                        Selector::Section(_) | Selector::Part(..) => out.push(s),
                        Selector::Entries(section, _) | Selector::None(section) => {
                            errors.push(format!(
                                "local \"{text}\": keep a section or a part of one local; choose the entries of {section} with \"{section}\" (a selection or \"none\")"
                            ));
                        }
                    }
                }
            }
            Err(e) => errors.push(format!("local: {e}")),
        }
    }
    if errors.is_empty() {
        Ok(out)
    } else {
        Err(errors)
    }
}

/// Applies what node `node` itself takes to its inherited `pieces` (AD-N8): `local` drops a
/// piece (or keeps a key of a whole section local), a selection of `streams`, `multiplexes`
/// or `transcoders` narrows the list pieces of that section, and `own` (the node's, else the
/// one of the cluster or group a stream piece comes from) keeps fields of the shared streams.
/// The pieces keep their scope and key. Without a node `sync` and without `own` nothing
/// changes.
pub fn narrow_pieces(
    cluster: &Cluster,
    node: &str,
    pieces: &mut Vec<Piece>,
) -> Result<(), Vec<String>> {
    let spec = cluster.node(node).and_then(|n| n.sync.as_ref());
    let own_of = |scope: &str| -> Vec<String> {
        if let Some(own) = spec.and_then(|s| s.own.as_ref()) {
            return stream_fields(own);
        }
        let sync = if scope == CLUSTER_SCOPE {
            cluster.sync.as_ref()
        } else {
            cluster
                .groups
                .iter()
                .find(|g| g.id == scope)
                .and_then(|g| g.sync.as_ref())
        };
        sync.map(|s| stream_fields(&s.own)).unwrap_or_default()
    };
    for p in pieces.iter_mut() {
        if p.section == "streams" && matches!(p.part, Part::Entries { .. }) {
            p.local_fields = own_of(&p.scope);
        }
    }
    let Some(spec) = spec else {
        return Ok(());
    };
    let local = local_selectors(spec)?;
    for selector in &local {
        match selector {
            Selector::Section(section) => pieces.retain(|p| p.section != *section),
            Selector::Part(section, key) => {
                pieces.retain(|p| !(p.section == *section && p.part == Part::Key(key.clone())));
                for p in pieces.iter_mut() {
                    if p.section == *section
                        && let Part::Whole { except } = &p.part
                        && !except.contains(key)
                        && !p.local_fields.contains(key)
                    {
                        p.local_fields.push(key.clone());
                        p.local_fields.sort();
                    }
                }
            }
            Selector::Entries(..) | Selector::None(_) => {}
        }
    }
    for (section, sel) in [
        ("streams", &spec.streams),
        ("multiplexes", &spec.multiplexes),
        ("transcoders", &spec.transcoders),
    ] {
        let Some(sel) = sel else { continue };
        let matches = selection(sel);
        for p in pieces.iter_mut() {
            if p.section == section && matches!(p.part, Part::Entries { .. }) {
                p.narrow = Some(matches.clone());
            }
        }
    }
    Ok(())
}

/// The pieces node `node` inherits from its cluster and groups, before what it takes itself
/// ([`node_pieces`] without [`narrow_pieces`]).
pub fn inherited_pieces(cluster: &Cluster, node: &str) -> Result<Vec<Piece>, Vec<String>> {
    let mut errors = Vec::new();
    let cluster_wide = match &cluster.sync {
        Some(spec) => spec_pieces(CLUSTER_SCOPE, spec).unwrap_or_else(|e| {
            errors.extend(e.into_iter().map(|m| format!("cluster.sync: {m}")));
            (Vec::new(), BTreeSet::new())
        }),
        None => (Vec::new(), BTreeSet::new()),
    };
    let mut groups: Vec<(String, Vec<Piece>)> = Vec::new();
    let mut overridden: BTreeSet<&'static str> = BTreeSet::new();
    for group in &cluster.groups {
        if !group.nodes.iter().any(|n| n == node) {
            continue;
        }
        let Some(spec) = &group.sync else { continue };
        match spec_pieces(&group.id, spec) {
            Ok((pieces, named)) => {
                overridden.extend(named);
                groups.push((group.id.clone(), pieces));
            }
            Err(e) => errors.extend(e.into_iter().map(|m| format!("group {}: {m}", group.id))),
        }
    }
    let mut out: Vec<Piece> = cluster_wide
        .0
        .into_iter()
        .filter(|p| !overridden.contains(p.section))
        .collect();
    for (i, (gid, pieces)) in groups.iter().enumerate() {
        for p in pieces {
            for (other, theirs) in &groups[..i] {
                if let Some(q) = theirs
                    .iter()
                    .find(|q| q.section == p.section && overlaps(&q.part, &p.part))
                {
                    errors.push(format!(
                        "node {node} is in groups {other} and {gid}, which both share {} (\"{}\" and \"{}\")",
                        p.section,
                        q.key(),
                        p.key()
                    ));
                }
            }
            out.push(p.clone());
        }
    }
    if errors.is_empty() {
        Ok(out)
    } else {
        Err(errors)
    }
}

/// Every piece of every scope (the documents the controller keeps). A `sync` that does not
/// parse contributes nothing (validation reports it).
#[must_use]
pub fn all_pieces(cluster: &Cluster) -> Vec<Piece> {
    let mut out = Vec::new();
    if let Some(spec) = &cluster.sync
        && let Ok((pieces, _)) = spec_pieces(CLUSTER_SCOPE, spec)
    {
        out.extend(pieces);
    }
    for group in &cluster.groups {
        if let Some(spec) = &group.sync
            && let Ok((pieces, _)) = spec_pieces(&group.id, spec)
        {
            out.extend(pieces);
        }
    }
    out
}

/// The shared documents: per scope ([`CLUSTER_SCOPE`] or a group id), per piece key, the
/// value (`null`: the part is unset, its default).
pub type Docs = BTreeMap<String, BTreeMap<String, Value>>;

/// The parts of the cluster section that every node takes from the controller: what is
/// shared and by whom.
#[derive(Debug, Clone, PartialEq, Default, Serialize, Deserialize)]
pub struct Manifest {
    /// `cluster.sync`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub sync: Option<ClusterSync>,
    /// `cluster.groups`.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub groups: Vec<ClusterGroup>,
    /// The policy of every node that has one (`cluster.nodes[].sync`, `.dvr` and
    /// `.transcoding`, the same keys of a neighbor node), in the order of the controller's node list (AD-N7).
    /// Only nodes of cluster protocol 1.2 know it; the controller refuses to introduce one
    /// before.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub nodes: Vec<NodePolicy>,
}

/// The policy of one node in the [`Manifest`].
#[derive(Debug, Clone, PartialEq, Default, Serialize, Deserialize)]
pub struct NodePolicy {
    /// The node id.
    pub id: String,
    /// What the node takes of the shared config.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub sync: Option<NodeSync>,
    /// The node's DVR policy.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub dvr: Option<NodeDvr>,
    /// The node's transcoding policy (its changes to shared profiles).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub transcoding: Option<NodeTranscoding>,
}

impl Manifest {
    /// The manifest of a cluster section.
    #[must_use]
    pub fn of(cluster: &Cluster) -> Self {
        Self {
            sync: cluster.sync.clone(),
            groups: cluster.groups.clone(),
            nodes: cluster
                .nodes
                .iter()
                .filter(|n| n.sync.is_some() || n.dvr.is_some() || n.transcoding.is_some())
                .map(|n| NodePolicy {
                    id: n.id.clone(),
                    sync: n.sync.clone(),
                    dvr: n.dvr.clone(),
                    transcoding: n.transcoding.clone(),
                })
                .collect(),
        }
    }

    /// The policy of node `id` (`None`: it takes what its cluster and groups share).
    #[must_use]
    pub fn node_sync(&self, id: &str) -> Option<NodeSync> {
        self.nodes
            .iter()
            .find(|n| n.id == id)
            .and_then(|n| n.sync.clone())
    }

    /// The transcoding policy of node `id` (`None`: it has none).
    #[must_use]
    pub fn node_transcoding(&self, id: &str) -> Option<NodeTranscoding> {
        self.nodes
            .iter()
            .find(|n| n.id == id)
            .and_then(|n| n.transcoding.clone())
    }

    /// The DVR policy of node `id` (`None`: it has none).
    #[must_use]
    pub fn node_dvr(&self, id: &str) -> Option<NodeDvr> {
        self.nodes
            .iter()
            .find(|n| n.id == id)
            .and_then(|n| n.dvr.clone())
    }

    /// Writes the manifest into `config`: the `sync` and `groups` of its cluster section and
    /// the policy of every node into the matching entry, in either spelling (a node the
    /// manifest names no policy for has none). Nothing without a cluster section.
    pub fn write_into(&self, config: &mut Config) {
        let Some(cluster) = config.cluster.as_mut() else {
            return;
        };
        cluster.sync.clone_from(&self.sync);
        cluster.groups.clone_from(&self.groups);
        crate::nodes::policy::set_node_syncs(config, |id| self.node_sync(id));
        crate::nodes::policy::set_node_dvrs(config, |id| self.node_dvr(id));
        crate::nodes::policy::set_node_transcodings(config, |id| self.node_transcoding(id));
    }

    /// Whether anything is shared.
    #[must_use]
    pub fn shares(&self) -> bool {
        self.sync.as_ref().is_some_and(|s| !s.share.is_empty())
            || self
                .groups
                .iter()
                .any(|g| g.sync.as_ref().is_some_and(|s| !s.share.is_empty()))
    }
}

/// The value of `piece` in the canonical JSON of a config, as this node takes it: the
/// entries it takes (with the fields it keeps for itself), a whole section without the keys
/// that stay local.
#[must_use]
pub fn extract_piece(config: &Value, piece: &Piece) -> Value {
    let section = config.get(piece.section);
    match &piece.part {
        Part::Whole { except } => match section {
            Some(Value::Object(map)) => {
                let mut map = map.clone();
                for k in except.iter().chain(&piece.local_fields) {
                    map.shift_remove(k);
                }
                if map.is_empty() {
                    Value::Null
                } else {
                    Value::Object(map)
                }
            }
            Some(v) => v.clone(),
            None => Value::Null,
        },
        Part::Key(key) => section
            .and_then(|s| s.get(key))
            .cloned()
            .unwrap_or(Value::Null),
        Part::Entries { .. } => Value::Array(
            section
                .and_then(Value::as_array)
                .into_iter()
                .flatten()
                .filter(|e| piece.takes(e))
                .cloned()
                .collect(),
        ),
    }
}

/// The shared value of `piece` in the canonical JSON of a config: [`extract_piece`] without
/// the fields of the entries this node keeps for itself. A change that leaves it as it was
/// changes nothing that is shared.
#[must_use]
pub fn shared_value(config: &Value, piece: &Piece) -> Value {
    let value = extract_piece(config, piece);
    match (&piece.part, value) {
        (Part::Entries { .. }, Value::Array(items)) if !piece.local_fields.is_empty() => {
            Value::Array(items.iter().map(|e| piece.masked(e)).collect())
        }
        (_, value) => value,
    }
}

/// The document of `piece` after the controller (which holds `value`, [`extract_piece`] of
/// its config) changed it, on top of `previous` (AD-N9): what the controller does not take
/// or keeps for itself is not its to change and stays as the previous document has it. A
/// stream new in the document starts with the controller's own fields; a document that did
/// not exist yet is the controller's value.
fn merge_kept(previous: Option<&Value>, piece: &Piece, value: Value) -> Value {
    let Some(previous) = previous else {
        return value;
    };
    match &piece.part {
        Part::Entries { .. } => {
            let key = piece.entry_key();
            let name = |e: &Value| e.get(key).and_then(Value::as_str).map(str::to_owned);
            let before: Vec<&Value> = previous.as_array().into_iter().flatten().collect();
            let mut out: Vec<Value> = Vec::new();
            for mut entry in value.as_array().cloned().unwrap_or_default() {
                let id = name(&entry);
                if let (Some(prior), Value::Object(map)) = (
                    before
                        .iter()
                        .find(|p| id.is_some() && name(p) == id && piece.takes(p)),
                    &mut entry,
                ) {
                    for f in &piece.local_fields {
                        match prior.get(f) {
                            Some(v) => {
                                map.insert(f.clone(), v.clone());
                            }
                            None => {
                                map.shift_remove(f);
                            }
                        }
                    }
                }
                out.push(entry);
            }
            for prior in before {
                if piece.holds(prior)
                    && !piece.accepts(prior)
                    && !out
                        .iter()
                        .any(|e| name(e).is_some() && name(e) == name(prior))
                {
                    out.push(prior.clone());
                }
            }
            Value::Array(out)
        }
        Part::Whole { .. } if !piece.local_fields.is_empty() => {
            let mut map = match value {
                Value::Object(map) => map,
                _ => Map::new(),
            };
            for f in &piece.local_fields {
                if let Some(v) = previous.get(f) {
                    map.insert(f.clone(), v.clone());
                }
            }
            if map.is_empty() {
                Value::Null
            } else {
                Value::Object(map)
            }
        }
        _ => value,
    }
}

/// Writes `value` as `piece` into the canonical JSON of a config. The rest of the section
/// stays as it is (the other keys, the entries the piece does not choose).
pub fn overlay_piece(config: &mut Value, piece: &Piece, value: &Value) -> Result<(), String> {
    let Some(root) = config.as_object_mut() else {
        return Err("the config is not an object".to_owned());
    };
    let section = piece.section;
    match &piece.part {
        Part::Whole { except } => {
            let kept: Map<String, Value> = match root.get(section) {
                Some(Value::Object(local)) => except
                    .iter()
                    .chain(&piece.local_fields)
                    .filter_map(|k| local.get(k).map(|v| (k.clone(), v.clone())))
                    .collect(),
                _ => Map::new(),
            };
            let next = match value {
                Value::Null => Value::Object(Map::new()),
                Value::Object(map) => {
                    let mut map = map.clone();
                    for k in except.iter().chain(&piece.local_fields) {
                        map.shift_remove(k);
                    }
                    Value::Object(map)
                }
                other if kind_of(section).map(|(_, k)| k) == Some(Kind::Value) => other.clone(),
                _ => return Err(format!("the shared value of {section} is not an object")),
            };
            let next = match next {
                Value::Object(mut map) => {
                    map.extend(kept);
                    if map.is_empty() && kind_of(section).map(|(_, k)| k) != Some(Kind::Value) {
                        Value::Null
                    } else {
                        Value::Object(map)
                    }
                }
                other => other,
            };
            if next.is_null() {
                root.shift_remove(section);
            } else {
                root.insert(section.to_owned(), next);
            }
        }
        Part::Key(key) => {
            // In place, so the section keeps its position in the document.
            if !root.get(section).is_some_and(Value::is_object) {
                root.shift_remove(section);
                root.insert(section.to_owned(), Value::Object(Map::new()));
            }
            if let Some(Value::Object(map)) = root.get_mut(section) {
                if value.is_null() {
                    map.shift_remove(key);
                } else {
                    map.insert(key.clone(), value.clone());
                }
                if map.is_empty() {
                    root.shift_remove(section);
                }
            }
        }
        Part::Entries { .. } => {
            let Some(entries) = value.as_array() else {
                return Err(format!("the shared value of {} is not a list", piece.key()));
            };
            if let Some(stray) = entries.iter().find(|e| !piece.holds(e)) {
                let name = stray
                    .get(piece.entry_key())
                    .and_then(Value::as_str)
                    .unwrap_or("?");
                return Err(format!(
                    "entry \"{name}\" of the shared {} does not belong to it",
                    piece.key()
                ));
            }
            // A shared entry the node already has (same id or name) takes the place of the
            // node's one; the others are appended in the order of the document. So applying
            // the documents of a config to that config changes nothing, and a node keeps the
            // order of its list when only the order of the document changes.
            //
            // What the node takes less (AD-N8, AD-N10): an entry its selection rejects is not
            // taken; the node's copy of it is removed only when it is the shared copy (equal
            // to the document's entry, apart from the fields the node keeps for itself), a
            // different entry with that id stays local. The fields the node keeps for itself
            // stay as the node has them; a stream that arrives new starts with the document's.
            let key = piece.entry_key();
            let name = |e: &Value| e.get(key).and_then(Value::as_str).map(str::to_owned);
            let (taken_docs, rejected): (Vec<&Value>, Vec<&Value>) =
                entries.iter().partition(|e| piece.accepts(e));
            let mut fresh: Vec<Option<&Value>> = taken_docs.into_iter().map(Some).collect();
            let mut list: Vec<Value> = Vec::new();
            let taken = root.get_mut(section).map(Value::take);
            if let Some(Value::Array(items)) = taken {
                for item in items {
                    if !piece.holds(&item) {
                        list.push(item);
                        continue;
                    }
                    let own = name(&item);
                    if !piece.accepts(&item) {
                        let shared_copy = rejected.iter().any(|e| {
                            own.is_some()
                                && name(e) == own
                                && piece.masked(e) == piece.masked(&item)
                        });
                        if !shared_copy {
                            list.push(item);
                        }
                        continue;
                    }
                    if let Some(slot) = fresh
                        .iter_mut()
                        .find(|s| s.is_some_and(|e| own.is_some() && name(e) == own))
                        && let Some(entry) = slot.take()
                    {
                        let mut entry = entry.clone();
                        if let Value::Object(map) = &mut entry {
                            for f in &piece.local_fields {
                                match item.get(f) {
                                    Some(v) => {
                                        map.insert(f.clone(), v.clone());
                                    }
                                    None => {
                                        map.shift_remove(f);
                                    }
                                }
                            }
                        }
                        list.push(entry);
                    }
                }
            }
            list.extend(fresh.into_iter().flatten().cloned());
            if list.is_empty() {
                root.shift_remove(section);
            } else {
                root.insert(section.to_owned(), Value::Array(list));
            }
        }
    }
    Ok(())
}

/// The documents of `pieces` read out of `config`.
#[must_use]
pub fn extract(config: &Config, pieces: &[Piece]) -> Docs {
    let json = serde_json::to_value(config).unwrap_or(Value::Null);
    let mut docs = Docs::new();
    for piece in pieces {
        docs.entry(piece.scope.clone())
            .or_default()
            .insert(piece.key(), extract_piece(&json, piece));
    }
    docs
}

/// Writes `docs` into `config` for `pieces` (as JSON). A piece that `docs` lacks changes
/// nothing. Two pieces of one list whose documents choose the same entry are a conflict.
pub fn overlay_json(config: &mut Value, pieces: &[Piece], docs: &Docs) -> Result<(), Vec<String>> {
    let found: Vec<(&Piece, &Value)> = pieces
        .iter()
        .filter_map(|p| docs.get(&p.scope)?.get(&p.key()).map(|v| (p, v)))
        .collect();
    let mut errors = Vec::new();
    for (p, v) in &found {
        if !matches!(p.part, Part::Entries { .. }) {
            continue;
        }
        // Every other piece of the list counts, with or without a document: the entry would
        // be removed again by the other piece, or claimed by it later.
        for q in pieces.iter().filter(|q| q.section == p.section && *q != *p) {
            for entry in v.as_array().into_iter().flatten() {
                if q.holds(entry) {
                    let name = entry
                        .get(p.entry_key())
                        .and_then(Value::as_str)
                        .unwrap_or("?");
                    errors.push(format!(
                        "entry \"{name}\" of {} belongs to {} as well",
                        p.describe(),
                        q.describe()
                    ));
                }
            }
        }
    }
    if !errors.is_empty() {
        return Err(errors);
    }
    for (p, v) in found {
        if let Err(e) = overlay_piece(config, p, v) {
            errors.push(e);
        }
    }
    if errors.is_empty() {
        Ok(())
    } else {
        Err(errors)
    }
}

/// The config of a node after the shared state: `local` with the `manifest` written into its
/// cluster section and the documents of its pieces over its own values. The result is parsed
/// but not validated (the caller validates it like any change). Errors are messages for
/// people.
pub fn overlay(local: &Config, manifest: &Manifest, docs: &Docs) -> Result<Config, Vec<String>> {
    let Some(cluster) = &local.cluster else {
        return Err(vec!["the node has no cluster section".to_owned()]);
    };
    let id = cluster.id.clone();
    let mut base = local.clone();
    manifest.write_into(&mut base);
    let pieces = base
        .cluster
        .as_ref()
        .map_or_else(|| Ok(Vec::new()), |c| node_pieces(c, &id))?;
    let mut json = serde_json::to_value(&base).map_err(|e| vec![e.to_string()])?;
    overlay_json(&mut json, &pieces, docs)?;
    crate::load::parse_value(&json).map_err(|e| vec![e.to_string()])
}

/// The documents after a change on the controller: the `previous` documents of the pieces
/// that still exist, with the pieces of the controller itself (`own`) read out of `config`.
/// The pieces of the scopes the controller is not subject to keep their documents, and so
/// do the parts of its pieces it does not take or keeps for itself (AD-N9: the controller
/// never shrinks a document it only partly takes).
#[must_use]
pub fn rebuild(previous: &Docs, config: &Config, own: &[Piece], all: &[Piece]) -> Docs {
    let keys: BTreeSet<(String, String)> = all.iter().map(|p| (p.scope.clone(), p.key())).collect();
    let mut docs = Docs::new();
    for (scope, pieces) in previous {
        for (key, value) in pieces {
            if keys.contains(&(scope.clone(), key.clone())) {
                docs.entry(scope.clone())
                    .or_default()
                    .insert(key.clone(), value.clone());
            }
        }
    }
    let json = serde_json::to_value(config).unwrap_or(Value::Null);
    for piece in own {
        let key = piece.key();
        let mut value = extract_piece(&json, piece);
        if piece.has_policy() {
            let prior = previous.get(&piece.scope).and_then(|d| d.get(&key));
            value = merge_kept(prior, piece, value);
        }
        docs.entry(piece.scope.clone())
            .or_default()
            .insert(key, value);
    }
    docs.retain(|_, d| !d.is_empty());
    docs
}

/// For a change made from a view of the config that lacked the shared state (a whole
/// `PUT /config` on a controller that had not applied the newest documents yet): every shared
/// part the change left as it was in `before` takes its document, and so does the manifest.
/// Parts the change did change keep the change. So a change built on a stale view never
/// reverts the shared state by accident.
pub fn refresh_untouched(
    before: &Config,
    after: &Config,
    manifest: &Manifest,
    docs: &Docs,
) -> Result<Config, Vec<String>> {
    let (Some(b), Some(a)) = (&before.cluster, &after.cluster) else {
        return Ok(after.clone());
    };
    let mut next = after.clone();
    if Manifest::of(a) == Manifest::of(b) {
        manifest.write_into(&mut next);
    }
    let pieces = next
        .cluster
        .as_ref()
        .map_or_else(|| Ok(Vec::new()), |c| node_pieces(c, &c.id))?;
    let jb = serde_json::to_value(before).map_err(|e| vec![e.to_string()])?;
    let mut json = serde_json::to_value(&next).map_err(|e| vec![e.to_string()])?;
    let untouched: Vec<Piece> = pieces
        .into_iter()
        .filter(|p| shared_value(&json, p) == shared_value(&jb, p))
        .collect();
    overlay_json(&mut json, &untouched, docs)?;
    crate::load::parse_value(&json).map_err(|e| vec![e.to_string()])
}

/// Whether a change from `before` to `after` on node `node` touches shared config: the
/// manifest, or a piece of the node (before or after the change) whose value differs.
#[must_use]
pub fn touches_shared(before: &Config, after: &Config) -> bool {
    let (Some(b), Some(a)) = (&before.cluster, &after.cluster) else {
        return false;
    };
    if !b.shares_config() && !a.shares_config() {
        return false;
    }
    if Manifest::of(b) != Manifest::of(a) {
        return true;
    }
    let mut pieces = node_pieces(b, &b.id).unwrap_or_default();
    pieces.extend(node_pieces(a, &a.id).unwrap_or_default());
    let jb = serde_json::to_value(before).unwrap_or(Value::Null);
    let ja = serde_json::to_value(after).unwrap_or(Value::Null);
    pieces
        .iter()
        .any(|p| shared_value(&jb, p) != shared_value(&ja, p))
}

/// The pieces of the node `config` belongs to (none without a cluster section or when nothing
/// is shared).
#[must_use]
pub fn pieces_of(config: &Config) -> Vec<Piece> {
    config
        .cluster
        .as_ref()
        .filter(|c| c.shares_config())
        .and_then(|c| node_pieces(c, &c.id).ok())
        .unwrap_or_default()
}

/// The documents of `pieces` read out of a config document as it is written (explicit values
/// kept), for putting those parts back as they were.
#[must_use]
pub fn extract_document(document: &Value, pieces: &[Piece]) -> Docs {
    let mut docs = Docs::new();
    for piece in pieces {
        docs.entry(piece.scope.clone())
            .or_default()
            .insert(piece.key(), extract_piece(document, piece));
    }
    docs
}

/// Whether a change of a node's config document (`before_doc` -> `after_doc`, the documents of
/// `before` and `after`) changes a shared part as it is written, also when the parsed config
/// stays the same (a default written down in a shared part).
#[must_use]
pub fn touches_shared_document(
    before: &Config,
    after: &Config,
    before_doc: &Value,
    after_doc: &Value,
) -> bool {
    let mut pieces = pieces_of(before);
    pieces.extend(pieces_of(after));
    pieces
        .iter()
        .any(|p| shared_value(before_doc, p) != shared_value(after_doc, p))
}

#[cfg(test)]
#[allow(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::needless_pass_by_value
)]
mod tests {
    use super::*;
    use proptest::prelude::*;
    use serde_json::json;

    fn sync(share: &[&str], exclude: &[&str]) -> ClusterSync {
        ClusterSync {
            share: share.iter().map(|s| (*s).to_owned()).collect(),
            exclude: exclude.iter().map(|s| (*s).to_owned()).collect(),
            own: Vec::new(),
        }
    }

    fn stream(id: &str, tags: &[&str]) -> Value {
        json!({ "id": id, "tags": tags,
            "inputs": [{ "type": "file", "id": "f", "path": format!("/{id}.ts") }] })
    }

    fn config(node: &str, extra: Value) -> Config {
        let mut base = json!({
            "version": 1,
            "cluster": {
                "id": node,
                "secret": "test-cluster-secret-0123456789abcdef",
                "allow_plaintext": true,
                "nodes": [
                    { "id": "a", "url": "http://127.0.0.1:1", "roles": ["controller"] },
                    { "id": "b", "url": "http://127.0.0.1:2", "roles": ["controller"] },
                    { "id": "c", "url": "http://127.0.0.1:3", "roles": ["controller"] }
                ]
            }
        });
        for (k, v) in extra.as_object().unwrap() {
            if k == "cluster" {
                for (ck, cv) in v.as_object().unwrap() {
                    base["cluster"][ck] = cv.clone();
                }
            } else {
                base[k] = v.clone();
            }
        }
        crate::load::parse_value(&base).unwrap()
    }

    #[test]
    fn selectors_parse_and_explain_mistakes() {
        assert_eq!(
            Selector::parse("streams:tag=news").unwrap(),
            vec![Selector::Entries(
                "streams",
                EntryMatch::Tag("news".to_owned())
            )]
        );
        assert_eq!(
            Selector::parse("settings.config_history").unwrap(),
            vec![Selector::Part("settings", "config_history".to_owned())]
        );
        let defaults = Selector::parse("defaults").unwrap();
        assert_eq!(defaults.len(), DEFAULTS.len() + DEFAULT_PARTS.len());
        assert!(defaults.contains(&Selector::Part("link", "mirrors".to_owned())));
        assert!(!defaults.contains(&Selector::Part("link", "peers".to_owned())));
        assert!(defaults.contains(&Selector::Part("link", "srt_passphrase".to_owned())));
        assert_eq!(
            Selector::parse("link.srt").unwrap(),
            vec![Selector::Part("link", "srt".to_owned())]
        );
        assert_eq!(
            Selector::parse("adapters:none").unwrap(),
            vec![Selector::None("adapters")]
        );
        for (bad, says) in [
            ("http", "not a section"),
            ("cluster", "not a section"),
            ("settings", "only be shared in parts"),
            ("settings.data_dir", "always local"),
            ("link.peers", "only link.mirrors"),
            ("link.srt_port", "only link.mirrors"),
            ("epg.nope", "no key"),
            ("adapters:tag=x", "have no tags"),
            ("auth:tag=x", "only lists"),
            ("streams:color=red", "use streams:tag"),
        ] {
            let e = Selector::parse(bad).unwrap_err();
            assert!(e.contains(says), "{bad}: {e}");
        }
        assert!(glob("npo-*", "npo-1"));
        assert!(glob("*-hd", "npo-1-hd"));
        assert!(glob("a*b*c", "aXXbYYc"));
        assert!(!glob("npo-*", "rtl-4"));
        assert!(!glob("a*a", "a"));
    }

    #[test]
    fn a_list_names_each_part_once() {
        assert!(check_sync(&sync(&["streams", "streams:tag=x"], &[]))[0].contains("overlaps"));
        assert!(check_sync(&sync(&["epg", "epg.sources"], &[]))[0].contains("overlaps"));
        assert!(check_sync(&sync(&["adapters:none", "adapters:id=a*"], &[]))[0].contains(":none"));
        assert!(check_sync(&sync(&["auth"], &["epg.sources"]))[0].contains("not shared whole"));
        assert!(check_sync(&sync(&["auth"], &["streams:tag=x"]))[0].contains("no entries"));
        assert!(check_sync(&sync(&["streams:tag=a", "streams:tag=b"], &[])).is_empty());
        assert!(check_sync(&sync(&["epg"], &["epg.sources"])).is_empty());
    }

    #[test]
    fn groups_win_per_section_and_conflicts_are_errors() {
        let c = config(
            "a",
            json!({ "cluster": {
                "sync": { "share": ["auth", "streams", "softcam"] },
                "groups": [
                    { "id": "g1", "nodes": ["a", "b"], "sync": { "share": ["streams:tag=news", "softcam:none"] } },
                    { "id": "g2", "nodes": ["a"], "sync": { "share": ["streams:tag=sport", "epg"] } },
                    { "id": "g3", "nodes": ["c"] }
                ]
            } }),
        );
        let cluster = c.cluster.as_ref().unwrap();
        let keys = |node: &str| -> Vec<String> {
            node_pieces(cluster, node)
                .unwrap()
                .iter()
                .map(|p| format!("{}/{}", p.scope, p.key()))
                .collect()
        };
        // a: auth from the cluster; streams and softcam overridden by its groups.
        assert_eq!(
            keys("a"),
            [
                "*/auth",
                "g1/streams:tag=news",
                "g2/streams:tag=sport",
                "g2/epg"
            ]
        );
        assert_eq!(keys("b"), ["*/auth", "g1/streams:tag=news"]);
        // c: its group shares nothing of its own, so the cluster-wide list applies.
        assert_eq!(keys("c"), ["*/auth", "*/streams", "*/softcam"]);
        // Two groups of one node sharing the same part.
        let mut bad = cluster.clone();
        bad.groups[1].sync = Some(sync(&["streams:tag=news"], &[]));
        let e = node_pieces(&bad, "a").unwrap_err();
        assert!(e[0].contains("groups g1 and g2"), "{e:?}");
        assert!(node_pieces(&bad, "b").is_ok());
        let mut bad = cluster.clone();
        bad.groups[1].sync = Some(sync(&["streams"], &[]));
        assert!(node_pieces(&bad, "a").is_err());
        assert_eq!(all_pieces(cluster).len(), 3 + 1 + 2);
    }

    #[test]
    fn overlay_replaces_the_shared_parts_and_keeps_the_rest() {
        let controller = config(
            "a",
            json!({
                "cluster": { "sync": { "share": ["streams:tag=news", "epg"], "exclude": ["epg.sources"] } },
                "streams": [stream("n1", &["news"]), stream("own-a", &[])],
                "epg": { "id_map": { "x": "y" } }
            }),
        );
        let follower = config(
            "b",
            json!({
                "streams": [stream("own-b", &[]), stream("n-old", &["news"])],
                "epg": { "id_map": { "old": "old" }, "sources": [] }
            }),
        );
        let manifest = Manifest::of(controller.cluster.as_ref().unwrap());
        let pieces = node_pieces(controller.cluster.as_ref().unwrap(), "a").unwrap();
        let docs = extract(&controller, &pieces);
        let out = overlay(&follower, &manifest, &docs).unwrap();
        let ids: Vec<&str> = out.streams.iter().map(|s| s.id.as_str()).collect();
        assert_eq!(ids, ["own-b", "n1"]);
        assert_eq!(out.epg.id_map.get("x").map(String::as_str), Some("y"));
        assert!(!out.epg.id_map.contains_key("old"));
        assert_eq!(out.cluster.as_ref().unwrap().id, "b");
        assert_eq!(out.cluster.as_ref().unwrap().sync, manifest.sync);
        // Applying again changes nothing.
        assert_eq!(overlay(&out, &manifest, &docs).unwrap(), out);
    }

    #[test]
    fn defaults_share_the_mirror_rules_and_never_the_peers() {
        let key = "0123456789abcdef0123456789abcdef";
        let controller = config(
            "a",
            json!({
                "cluster": { "sync": { "share": ["defaults"] } },
                "link": {
                    "peers": [{ "id": "edge", "key": key }],
                    "mirrors": [{ "id": "m", "from": ["b"], "nodes": ["c"] }]
                }
            }),
        );
        let follower = config(
            "c",
            json!({ "link": { "peers": [{ "id": "other", "key": key }] } }),
        );
        let manifest = Manifest::of(controller.cluster.as_ref().unwrap());
        let pieces = node_pieces(controller.cluster.as_ref().unwrap(), "a").unwrap();
        assert!(pieces.iter().any(|p| p.section == "link"));
        let out = overlay(&follower, &manifest, &extract(&controller, &pieces)).unwrap();
        // The rule arrives; the follower keeps its own peers.
        assert_eq!(out.link.mirrors.len(), 1);
        assert_eq!(out.link.mirrors[0].nodes, ["c"]);
        assert_eq!(out.link.peers.len(), 1);
        assert_eq!(out.link.peers[0].id, "other");
    }

    #[test]
    fn a_part_that_stops_being_shared_keeps_the_nodes_value() {
        let shared = config(
            "b",
            json!({ "cluster": { "sync": { "share": ["epg"] } }, "epg": { "id_map": { "k": "v1" } } }),
        );
        let mut docs = Docs::new();
        docs.entry(CLUSTER_SCOPE.to_owned())
            .or_default()
            .insert("epg".to_owned(), json!({ "id_map": { "k": "v2" } }));
        let manifest = Manifest::of(shared.cluster.as_ref().unwrap());
        let applied = overlay(&shared, &manifest, &docs).unwrap();
        assert_eq!(applied.epg.id_map["k"], "v2");
        // epg becomes local: the manifest changes, the document of epg is no longer applied.
        let local = Manifest {
            sync: Some(sync(&["auth"], &[])),
            groups: Vec::new(),
            nodes: Vec::new(),
        };
        let mut other = docs.clone();
        other
            .get_mut(CLUSTER_SCOPE)
            .unwrap()
            .insert("epg".to_owned(), json!({ "id_map": { "k": "v3" } }));
        let after = overlay(&applied, &local, &other).unwrap();
        assert_eq!(after.epg.id_map["k"], "v2", "the last received value stays");
        // A piece the document lacks changes nothing either.
        let empty = overlay(&applied, &manifest, &Docs::new()).unwrap();
        assert_eq!(empty.epg.id_map["k"], "v2");
    }

    #[test]
    fn an_entry_two_pieces_choose_is_a_conflict() {
        let c = config(
            "a",
            json!({ "cluster": {
                "groups": [
                    { "id": "g1", "nodes": ["a"], "sync": { "share": ["streams:tag=news"] } },
                    { "id": "g2", "nodes": ["a"], "sync": { "share": ["streams:tag=sport"] } }
                ]
            } }),
        );
        let manifest = Manifest::of(c.cluster.as_ref().unwrap());
        let mut docs = Docs::new();
        docs.entry("g1".to_owned()).or_default().insert(
            "streams:tag=news".to_owned(),
            json!([stream("both", &["news", "sport"])]),
        );
        let e = overlay(&c, &manifest, &docs).unwrap_err();
        assert!(e[0].contains("belongs to"), "{e:?}");
        // An entry that does not match its own selector is refused too.
        let mut docs = Docs::new();
        docs.entry("g1".to_owned()).or_default().insert(
            "streams:tag=news".to_owned(),
            json!([stream("x", &["other"])]),
        );
        assert!(overlay(&c, &manifest, &docs).unwrap_err()[0].contains("does not belong"));
    }

    #[test]
    fn rebuild_keeps_the_documents_of_other_scopes() {
        let c = config(
            "a",
            json!({ "cluster": {
                "groups": [
                    { "id": "g1", "nodes": ["a"], "sync": { "share": ["epg"] } },
                    { "id": "g2", "nodes": ["b"], "sync": { "share": ["streams"] } }
                ]
            }, "epg": { "id_map": { "a": "b" } } }),
        );
        let cluster = c.cluster.as_ref().unwrap();
        let mut previous = Docs::new();
        previous
            .entry("g2".to_owned())
            .or_default()
            .insert("streams".to_owned(), json!([stream("s", &[])]));
        previous
            .entry("gone".to_owned())
            .or_default()
            .insert("auth".to_owned(), json!({}));
        let own = node_pieces(cluster, "a").unwrap();
        let docs = rebuild(&previous, &c, &own, &all_pieces(cluster));
        assert_eq!(docs["g2"]["streams"][0]["id"], "s");
        assert_eq!(docs["g1"]["epg"]["id_map"]["a"], "b");
        assert!(!docs.contains_key("gone"));
    }

    #[test]
    fn a_change_from_a_stale_view_keeps_the_shared_state_where_it_changed_nothing() {
        let before = config(
            "a",
            json!({ "cluster": { "sync": { "share": ["streams", "epg"] } },
                    "streams": [stream("old", &[])], "epg": { "id_map": { "k": "old" } } }),
        );
        let mut docs = Docs::new();
        let doc = docs.entry(CLUSTER_SCOPE.to_owned()).or_default();
        doc.insert("streams".to_owned(), json!([stream("new", &[])]));
        doc.insert("epg".to_owned(), json!({ "id_map": { "k": "shared" } }));
        let manifest = Manifest::of(before.cluster.as_ref().unwrap());
        // The change only edits the EPG map: the streams take the shared state, the EPG map
        // keeps the change.
        let mut after = before.clone();
        after.epg.id_map.insert("k".to_owned(), "edited".to_owned());
        let out = refresh_untouched(&before, &after, &manifest, &docs).unwrap();
        assert_eq!(out.streams[0].id, "new");
        assert_eq!(out.epg.id_map["k"], "edited");
    }

    #[test]
    fn touches_shared_sees_shared_parts_and_the_manifest_only() {
        let before = config(
            "b",
            json!({ "cluster": { "sync": { "share": ["epg"] } }, "streams": [stream("s", &[])] }),
        );
        let mut local = before.clone();
        local.streams[0].name = Some("x".to_owned());
        assert!(!touches_shared(&before, &local));
        let mut shared = before.clone();
        shared.epg.id_map.insert("a".to_owned(), "b".to_owned());
        assert!(touches_shared(&before, &shared));
        let mut manifest = before.clone();
        manifest.cluster.as_mut().unwrap().sync = None;
        assert!(touches_shared(&before, &manifest));
        let plain = config("b", json!({}));
        let mut changed = plain.clone();
        changed.epg.id_map.insert("a".to_owned(), "b".to_owned());
        assert!(!touches_shared(&plain, &changed));
    }

    /// `node`'s policy as the manifest carries it.
    fn with_policy(manifest: &Manifest, node: &str, sync: Value) -> Manifest {
        let mut m = manifest.clone();
        m.nodes.retain(|n| n.id != node);
        m.nodes.push(NodePolicy {
            id: node.to_owned(),
            sync: Some(serde_json::from_value(sync).unwrap()),
            ..NodePolicy::default()
        });
        m
    }

    fn stream_c(id: &str, tags: &[&str], category: Option<&str>, path: &str) -> Value {
        let mut s = json!({ "id": id, "tags": tags,
            "inputs": [{ "type": "file", "id": "f", "path": path }] });
        if let Some(c) = category {
            s["category"] = json!(c);
        }
        s
    }

    fn ids(c: &Config) -> Vec<&str> {
        c.streams.iter().map(|s| s.id.as_str()).collect()
    }

    #[test]
    fn without_a_node_policy_nothing_changes() {
        let c = config(
            "a",
            json!({ "cluster": { "sync": { "share": ["defaults"] } },
                    "streams": [stream("s", &["news"])] }),
        );
        let cluster = c.cluster.as_ref().unwrap();
        let pieces = node_pieces(cluster, "a").unwrap();
        assert_eq!(pieces, inherited_pieces(cluster, "a").unwrap());
        assert!(pieces.iter().all(|p| !p.has_policy()));
        // The manifest serialises as before: no `nodes` key, no `own`.
        let m = serde_json::to_value(Manifest::of(cluster)).unwrap();
        assert_eq!(m, json!({ "sync": { "share": ["defaults"] } }));
        // Rebuilding on top of any previous document gives what extracting gives.
        let mut previous = Docs::new();
        previous
            .entry(CLUSTER_SCOPE.to_owned())
            .or_default()
            .insert("streams".to_owned(), json!([stream("gone", &[])]));
        assert_eq!(
            rebuild(&previous, &c, &pieces, &all_pieces(cluster)),
            extract(&c, &pieces)
        );
    }

    #[test]
    fn local_drops_pieces_and_keeps_keys_of_a_whole_section() {
        let c = config(
            "a",
            json!({ "cluster": {
                "sync": { "share": ["users", "epg", "settings.config_history", "streams"] },
                "nodes": [
                    { "id": "a", "url": "http://127.0.0.1:1", "roles": ["controller"] },
                    { "id": "b", "url": "http://127.0.0.1:2",
                      "sync": { "local": ["users", "epg.id_map", "settings.config_history"],
                                "transcoders": { "ids": ["t1"] } } }
                ] } }),
        );
        let cluster = c.cluster.as_ref().unwrap();
        let keys: Vec<String> = node_pieces(cluster, "b")
            .unwrap()
            .iter()
            .map(Piece::key)
            .collect();
        assert_eq!(keys, ["epg", "streams"]);
        let epg = node_pieces(cluster, "b").unwrap();
        assert_eq!(epg[0].local_fields, ["id_map"]);
        // A selection of a section that is not shared narrows nothing (validation warns).
        assert!(epg[1].narrow.is_none());
        // Entries are chosen by a selection, not by `local`.
        let mut bad = cluster.clone();
        bad.nodes[1].sync.as_mut().unwrap().local = vec!["streams:tag=x".to_owned()];
        let e = node_pieces(&bad, "b").unwrap_err();
        assert!(e[0].contains("node b: local \"streams:tag=x\""), "{e:?}");
    }

    #[test]
    fn a_local_key_of_a_whole_section_keeps_the_nodes_value() {
        let controller = config(
            "a",
            json!({ "cluster": { "sync": { "share": ["epg"] } },
                    "epg": { "id_map": { "k": "shared" }, "sources": [] } }),
        );
        let follower = config("b", json!({ "epg": { "id_map": { "k": "mine" } } }));
        let manifest = with_policy(
            &Manifest::of(controller.cluster.as_ref().unwrap()),
            "b",
            json!({ "local": ["epg.id_map"] }),
        );
        let docs = extract(
            &controller,
            &node_pieces(controller.cluster.as_ref().unwrap(), "a").unwrap(),
        );
        let out = overlay(&follower, &manifest, &docs).unwrap();
        assert_eq!(out.epg.id_map["k"], "mine");
        // The policy reached the follower's own entry.
        let own = out.cluster.as_ref().unwrap().node("b").unwrap();
        assert_eq!(own.sync.as_ref().unwrap().local, ["epg.id_map"]);
        // A change of the local key is not a change of shared config; of the rest it is.
        let mut local = out.clone();
        local.epg.id_map.insert("k".to_owned(), "other".to_owned());
        assert!(!touches_shared(&out, &local));
        // A controller that keeps the key local does not change it in the document.
        let ctrl = overlay(
            &config("a", json!({ "epg": { "id_map": { "k": "controller" } } })),
            &with_policy(&manifest, "a", json!({ "local": ["epg.id_map"] })),
            &docs,
        )
        .unwrap();
        let cluster = ctrl.cluster.as_ref().unwrap();
        let next = rebuild(
            &docs,
            &ctrl,
            &node_pieces(cluster, "a").unwrap(),
            &all_pieces(cluster),
        );
        assert_eq!(next[CLUSTER_SCOPE]["epg"]["id_map"]["k"], "shared");
    }

    #[test]
    fn narrowing_removes_only_the_shared_copies() {
        let controller = config(
            "a",
            json!({ "cluster": { "sync": { "share": ["streams:tag=shared"] } },
                    "streams": [stream_c("hd1", &["shared", "hd"], None, "/1"),
                                stream_c("sd1", &["shared", "sd"], None, "/2"),
                                stream_c("sd2", &["shared", "sd"], Some("radio"), "/3")] }),
        );
        let manifest = Manifest::of(controller.cluster.as_ref().unwrap());
        let docs = extract(
            &controller,
            &node_pieces(controller.cluster.as_ref().unwrap(), "a").unwrap(),
        );
        let follower = overlay(
            &config(
                "b",
                json!({ "streams": [stream_c("mine", &[], None, "/m")] }),
            ),
            &manifest,
            &docs,
        )
        .unwrap();
        assert_eq!(ids(&follower), ["mine", "hd1", "sd1", "sd2"]);
        // The follower changed its copy of sd2 (a leftover from before the cluster).
        let mut changed = follower.clone();
        changed.streams[3].name = Some("kept".to_owned());
        let narrowed = with_policy(
            &manifest,
            "b",
            json!({ "streams": { "tags": ["hd"], "categories": ["tv"] } }),
        );
        let out = overlay(&changed, &narrowed, &docs).unwrap();
        // sd1 was the shared copy and goes; sd2 differs and stays local; hd1 stays shared.
        assert_eq!(ids(&out), ["mine", "hd1", "sd2"]);
        assert_eq!(overlay(&out, &narrowed, &docs).unwrap(), out);
        // A change of a stream the node does not take is local.
        let mut local = out.clone();
        local.streams[2].name = Some("again".to_owned());
        assert!(!touches_shared(&out, &local));
        // None at all: every shared copy goes.
        let none = with_policy(&manifest, "b", json!({ "streams": "none" }));
        assert_eq!(ids(&overlay(&follower, &none, &docs).unwrap()), ["mine"]);
        // By category.
        let radio = with_policy(
            &manifest,
            "b",
            json!({ "streams": { "categories": ["radio"] } }),
        );
        assert_eq!(
            ids(&overlay(&follower, &radio, &docs).unwrap()),
            ["mine", "sd2"]
        );
    }

    #[test]
    fn own_fields_stay_and_a_new_stream_starts_from_the_document() {
        let controller = config(
            "a",
            json!({ "cluster": { "sync": { "share": ["streams"], "own": ["inputs"] } },
                    "streams": [stream_c("s1", &[], None, "/ctrl-1")] }),
        );
        let cluster = controller.cluster.as_ref().unwrap();
        let manifest = Manifest::of(cluster);
        let pieces = node_pieces(cluster, "a").unwrap();
        assert_eq!(pieces[0].local_fields, ["backup", "inputs"]);
        let docs = rebuild(&Docs::new(), &controller, &pieces, &all_pieces(cluster));
        // A stream that arrives new starts with the document's inputs.
        let follower = overlay(&config("b", json!({})), &manifest, &docs).unwrap();
        assert_eq!(
            serde_json::to_value(&follower.streams[0].inputs).unwrap()[0]["path"],
            "/ctrl-1"
        );
        // The follower changes its inputs: a local change.
        let mut own = follower.clone();
        own.streams[0].inputs =
            serde_json::from_value(json!([{ "type": "file", "id": "f", "path": "/b-1" }])).unwrap();
        assert!(!touches_shared(&follower, &own));
        let mut named = follower.clone();
        named.streams[0].name = Some("x".to_owned());
        assert!(touches_shared(&follower, &named));
        // The controller renames the stream and changes its own inputs: the follower takes
        // the name and keeps its inputs; the document keeps the inputs it had.
        let mut edited = controller.clone();
        edited.streams[0].name = Some("News".to_owned());
        edited.streams[0].inputs =
            serde_json::from_value(json!([{ "type": "file", "id": "f", "path": "/ctrl-2" }]))
                .unwrap();
        let next = rebuild(&docs, &edited, &pieces, &all_pieces(cluster));
        assert_eq!(
            next[CLUSTER_SCOPE]["streams"][0]["inputs"][0]["path"],
            "/ctrl-1"
        );
        let after = overlay(&own, &manifest, &next).unwrap();
        assert_eq!(after.streams[0].name.as_deref(), Some("News"));
        assert_eq!(
            serde_json::to_value(&after.streams[0].inputs).unwrap()[0]["path"],
            "/b-1"
        );
        // A node that sets `own: []` takes the inputs as well.
        let full = with_policy(&manifest, "b", json!({ "own": [] }));
        let taken = overlay(&own, &full, &next).unwrap();
        assert_eq!(
            serde_json::to_value(&taken.streams[0].inputs).unwrap()[0]["path"],
            "/ctrl-1"
        );
    }

    #[test]
    fn a_narrowing_controller_never_shrinks_the_document() {
        let full = config(
            "a",
            json!({ "cluster": { "sync": { "share": ["streams"] } },
                    "streams": [stream_c("hd1", &["hd"], None, "/1"), stream_c("sd1", &["sd"], None, "/2")] }),
        );
        let cluster = full.cluster.as_ref().unwrap();
        let docs = extract(&full, &node_pieces(cluster, "a").unwrap());
        // Node b becomes controller; it takes hd only.
        let manifest = with_policy(
            &Manifest::of(cluster),
            "b",
            json!({ "streams": { "tags": ["hd"] } }),
        );
        let b = overlay(&config("b", json!({})), &manifest, &docs).unwrap();
        assert_eq!(ids(&b), ["hd1"]);
        let mut changed = b;
        changed
            .streams
            .push(serde_json::from_value(stream_c("hd2", &["hd"], None, "/3")).unwrap());
        let bc = changed.cluster.as_ref().unwrap();
        let next = rebuild(
            &docs,
            &changed,
            &node_pieces(bc, "b").unwrap(),
            &all_pieces(bc),
        );
        let doc: Vec<&str> = next[CLUSTER_SCOPE]["streams"]
            .as_array()
            .unwrap()
            .iter()
            .map(|e| e["id"].as_str().unwrap())
            .collect();
        assert_eq!(doc, ["hd1", "hd2", "sd1"]);
        // A node that takes everything gets the full list.
        let c = overlay(&config("c", json!({})), &manifest, &next).unwrap();
        assert_eq!(ids(&c), ["hd1", "hd2", "sd1"]);
    }

    /// Selector lists for the property tests.
    const SPECS: &[&[&str]] = &[
        &["streams"],
        &["streams:tag=news"],
        &["streams:tag=news", "epg.id_map"],
        &["streams:id=s1*", "streams:id=s2*"],
        &["epg"],
        &["epg.id_map"],
        &["users", "streams:id=s2"],
        &["settings.config_history", "users"],
        &["defaults"],
    ];

    fn arb_config(node: &'static str) -> impl Strategy<Value = Config> {
        let streams = proptest::collection::vec(
            (
                0u8..6,
                proptest::sample::subsequence(vec!["news", "sport", "local"], 0..=2),
            ),
            0..5,
        );
        let users = proptest::collection::vec(0u8..4, 0..3);
        let id_map = proptest::collection::btree_map("[a-c]", "[x-z]", 0..3);
        (streams, users, id_map, proptest::option::of(1u32..9)).prop_map(
            move |(streams, users, id_map, keep)| {
                let mut seen = BTreeSet::new();
                let streams: Vec<Value> = streams
                    .into_iter()
                    .filter(|(i, _)| seen.insert(*i))
                    .map(|(i, tags)| stream(&format!("s{i}{node}"), &tags))
                    .collect();
                let mut seen = BTreeSet::new();
                let users: Vec<Value> = users
                    .into_iter()
                    .filter(|i| seen.insert(*i))
                    .map(|i| {
                        json!({ "name": format!("u{i}{node}"),
                            "password_hash": "$argon2id$v=19$m=19456,t=2,p=1$c2FsdHNhbHQ$aGFzaGhhc2hoYXNoaGFzaA",
                            "role": "admin" })
                    })
                    .collect();
                let mut extra = json!({ "streams": streams, "users": users, "epg": { "id_map": id_map } });
                if let Some(keep) = keep {
                    extra["settings"] = json!({ "config_history": { "keep": keep } });
                }
                config(node, extra)
            },
        )
    }

    /// Streams with ids from one pool (`s0`..`s5`), so the lists of two nodes overlap.
    fn arb_streams(max: usize) -> impl Strategy<Value = Vec<Value>> {
        proptest::collection::vec(
            (
                0u8..6,
                proptest::sample::subsequence(vec!["news", "sport", "hd"], 0..=2),
                proptest::option::of(proptest::sample::select(vec!["tv", "radio"])),
                0u8..3,
            ),
            0..max,
        )
        .prop_map(|items| {
            let mut seen = BTreeSet::new();
            items
                .into_iter()
                .filter(|(i, ..)| seen.insert(*i))
                .map(|(i, tags, category, path)| {
                    stream_c(&format!("s{i}"), &tags, category, &format!("/{path}"))
                })
                .collect()
        })
    }

    /// Share lists for the property tests of node policies.
    const STREAM_SPECS: &[&[&str]] = &[
        &["streams"],
        &["streams:tag=news"],
        &["streams:id=s1*", "streams:id=s3*"],
    ];

    /// Node policies for the property tests.
    fn policies() -> Vec<Value> {
        vec![
            json!({ "streams": "none" }),
            json!({ "streams": { "tags": ["hd"] } }),
            json!({ "streams": { "categories": ["tv"] } }),
            json!({ "streams": { "ids": ["s0", "s3"] }, "own": ["inputs"] }),
            json!({ "streams": { "tags": ["news"], "categories": ["radio"] }, "own": ["outputs"] }),
            json!({ "own": ["inputs", "outputs"] }),
            json!({}),
        ]
    }

    fn with_streams(node: &str, spec: &[&str], streams: Vec<Value>) -> Config {
        config(
            node,
            json!({ "cluster": { "sync": { "share": spec } }, "streams": streams }),
        )
    }

    /// The stream piece of `node` in `config` (the property tests share streams only).
    fn stream_piece(config: &Config, node: &str) -> Vec<Piece> {
        node_pieces(config.cluster.as_ref().unwrap(), node).unwrap()
    }

    fn stream_list(c: &Config) -> Vec<Value> {
        serde_json::to_value(c).unwrap()["streams"]
            .as_array()
            .cloned()
            .unwrap_or_default()
    }

    fn doc_entries(docs: &Docs) -> Vec<(String, Value)> {
        docs.iter()
            .flat_map(|(scope, d)| {
                d.iter()
                    .map(move |(k, v)| (scope.clone(), k.clone(), v.clone()))
            })
            .flat_map(|(scope, key, v)| {
                v.as_array()
                    .cloned()
                    .unwrap_or_default()
                    .into_iter()
                    .map(move |e| (format!("{scope}/{key}"), e))
            })
            .collect()
    }

    proptest! {
        #![proptest_config(ProptestConfig::with_cases(256))]
        /// A node's applied config never holds a shared entry its selection rejects, and
        /// narrowing removes nothing but such copies (AD-N10).
        #[test]
        fn narrowing_removes_only_shared_copies(
            controller in arb_streams(6),
            local in arb_streams(4),
            spec in 0..STREAM_SPECS.len(),
            policy in 0..7usize,
        ) {
            let controller = with_streams("a", STREAM_SPECS[spec], controller);
            let mut local_streams = local;
            local_streams.push(stream_c("own-b", &[], None, "/b"));
            let local = with_streams("b", STREAM_SPECS[spec], local_streams);
            let manifest = Manifest::of(controller.cluster.as_ref().unwrap());
            let docs = extract(&controller, &stream_piece(&controller, "a"));
            let Ok(full) = overlay(&local, &manifest, &docs) else { return Ok(()) };
            let narrowed = with_policy(&manifest, "b", policies()[policy].clone());
            let out = overlay(&full, &narrowed, &docs).unwrap();
            prop_assert_eq!(&overlay(&out, &narrowed, &docs).unwrap(), &out);
            let pieces = stream_piece(&out, "b");
            let before = stream_list(&full);
            let after = stream_list(&out);
            let copy = |x: &Value, e: &Value, p: &Piece| x["id"] == e["id"] && p.masked(x) == p.masked(e);
            for p in &pieces {
                for e in docs[&p.scope][&p.key()].as_array().unwrap() {
                    if p.accepts(e) {
                        // Every entry it takes is there.
                        prop_assert!(after.iter().any(|x| x["id"] == e["id"]), "{} missing", e["id"]);
                    } else {
                        // No shared copy of an entry it rejects.
                        prop_assert!(!after.iter().any(|x| copy(x, e, p)), "{} kept", e["id"]);
                    }
                }
            }
            // What went was a shared copy of a rejected entry.
            for x in &before {
                if after.contains(x) || after.iter().any(|y| y["id"] == x["id"]) {
                    continue;
                }
                let shared = pieces.iter().any(|p| {
                    docs[&p.scope][&p.key()].as_array().unwrap().iter().any(|e| !p.accepts(e) && copy(x, e, p))
                });
                prop_assert!(shared, "{} removed but not a shared copy", x["id"]);
            }
        }

        /// A controller that takes less never shrinks a document (AD-N9): rebuilding after
        /// its change keeps what it does not take and the fields it keeps for itself, and a
        /// node that takes everything gets the full list.
        #[test]
        fn a_partly_taking_controller_keeps_the_documents_whole(
            first in arb_streams(6),
            local in arb_streams(4),
            spec in 0..STREAM_SPECS.len(),
            policy in 0..7usize,
            op in 0..4u8,
            tags in proptest::sample::subsequence(vec!["news", "sport", "hd"], 0..=2),
        ) {
            let full = with_streams("a", STREAM_SPECS[spec], first);
            let docs = extract(&full, &stream_piece(&full, "a"));
            let manifest = with_policy(
                &Manifest::of(full.cluster.as_ref().unwrap()),
                "b",
                policies()[policy].clone(),
            );
            let Ok(b) = overlay(&with_streams("b", STREAM_SPECS[spec], local), &manifest, &docs) else {
                return Ok(());
            };
            let pieces = stream_piece(&b, "b");
            let mut changed = stream_list(&b);
            let taken = changed.iter().position(|x| pieces.iter().any(|p| p.takes(x)));
            match (op, taken) {
                (0, _) => {
                    if !changed.iter().any(|x| x["id"] == "new") {
                        changed.push(stream_c("new", &tags, None, "/new"));
                    }
                }
                (1, Some(i)) => changed[i]["name"] = json!("renamed"),
                (2, Some(i)) => { changed.remove(i); }
                (3, Some(i)) => changed[i]["inputs"][0]["path"] = json!("/changed"),
                _ => {}
            }
            let mut json = serde_json::to_value(&b).unwrap();
            json["streams"] = Value::Array(changed);
            let b2 = crate::load::parse_value(&json).unwrap();
            let cluster = b2.cluster.as_ref().unwrap();
            let next = rebuild(&docs, &b2, &pieces, &all_pieces(cluster));
            let after = doc_entries(&next);
            let b2_list = stream_list(&b2);
            for p in &pieces {
                for e in docs[&p.scope][&p.key()].as_array().unwrap() {
                    let in_next = |f: &dyn Fn(&Value) -> bool| after.iter().any(|(_, x)| x["id"] == e["id"] && f(x));
                    if !p.accepts(e) {
                        // What it does not take stays as it was (unless it took over that id).
                        let took = b2_list.iter().any(|x| x["id"] == e["id"] && p.takes(x));
                        prop_assert!(took || in_next(&|x| x == e), "{} changed or lost", e["id"]);
                    } else {
                        // Its own fields keep the document's value.
                        for f in &p.local_fields {
                            prop_assert!(!in_next(&|x: &Value| x.get(f) != e.get(f)), "{}.{f} changed", e["id"]);
                        }
                    }
                }
            }
            // A node that takes everything gets the document's list: all of it.
            let c = overlay(&with_streams("c", STREAM_SPECS[spec], Vec::new()), &manifest, &next).unwrap();
            let c_ids: BTreeSet<String> = stream_list(&c).iter().map(|x| x["id"].as_str().unwrap().to_owned()).collect();
            let doc_ids: BTreeSet<String> = after.iter().map(|(_, x)| x["id"].as_str().unwrap().to_owned()).collect();
            prop_assert_eq!(c_ids, doc_ids);
            // The documents of the controller change nothing in its own config.
            prop_assert_eq!(&overlay(&b2, &manifest, &next).unwrap(), &b2);
        }

        /// A node that is not the controller may change the fields it keeps for itself and
        /// the streams it does not take, and nothing else that is shared.
        #[test]
        fn a_node_changes_its_own_fields_and_nothing_shared(
            controller in arb_streams(6),
            spec in 0..STREAM_SPECS.len(),
            policy in 0..7usize,
            field in proptest::sample::select(vec!["inputs", "outputs", "name", "description"]),
        ) {
            let controller = with_streams("a", STREAM_SPECS[spec], controller);
            let docs = extract(&controller, &stream_piece(&controller, "a"));
            let manifest = with_policy(
                &Manifest::of(controller.cluster.as_ref().unwrap()),
                "b",
                policies()[policy].clone(),
            );
            let b = overlay(&with_streams("b", STREAM_SPECS[spec], Vec::new()), &manifest, &docs).unwrap();
            let pieces = stream_piece(&b, "b");
            let list = stream_list(&b);
            for (i, x) in list.iter().enumerate() {
                let mut changed = list.clone();
                changed[i][field] = match field {
                    "inputs" => json!([{ "type": "file", "id": "g", "path": "/other" }]),
                    "outputs" => json!([{ "type": "http_ts", "id": "p" }]),
                    _ => json!("changed"),
                };
                let mut json = serde_json::to_value(&b).unwrap();
                json["streams"] = Value::Array(changed);
                let b2 = crate::load::parse_value(&json).unwrap();
                let own = pieces.iter().any(|p| p.takes(x) && p.local_fields.iter().any(|f| f == field));
                let taken = pieces.iter().any(|p| p.takes(x));
                prop_assert_eq!(touches_shared(&b, &b2), taken && !own, "{} {}", x["id"], field);
            }
        }


        /// extract(overlay(local, docs)) gives back the documents, and overlay keeps every
        /// part of the local config that is not shared.
        #[test]
        fn overlay_and_extract_round_trip(
            controller in arb_config("a"),
            local in arb_config("b"),
            spec in 0..SPECS.len(),
        ) {
            let mut controller = controller;
            controller.cluster.as_mut().unwrap().sync = Some(sync(SPECS[spec], &[]));
            let cluster = controller.cluster.clone().unwrap();
            let manifest = Manifest::of(&cluster);
            let pieces = node_pieces(&cluster, "b").unwrap();
            let docs = extract(&controller, &node_pieces(&cluster, "a").unwrap());
            let out = overlay(&local, &manifest, &docs).unwrap();
            // Round trip: the shared parts are exactly the documents.
            prop_assert_eq!(&extract(&out, &pieces), &docs);
            // Idempotent.
            prop_assert_eq!(&overlay(&out, &manifest, &docs).unwrap(), &out);
            // The documents of a config change nothing in that config (the controller does
            // not write again what it just wrote), whatever the order of its lists.
            prop_assert_eq!(&overlay(&controller, &manifest, &docs).unwrap(), &controller);
            // A shuffled document does not reorder a node that has the entries already.
            let mut reversed = docs;
            for doc in reversed.values_mut() {
                for value in doc.values_mut() {
                    if let Value::Array(items) = value {
                        items.reverse();
                    }
                }
            }
            prop_assert_eq!(&overlay(&out, &manifest, &reversed).unwrap(), &out);
            // Local keys untouched: every value no piece covers is the local one.
            let lj = serde_json::to_value(&local).unwrap();
            let oj = serde_json::to_value(&out).unwrap();
            for key in ["streams", "users"] {
                let piece_of = |e: &Value| pieces.iter().any(|p| p.section == key && p.holds(e));
                let keep = |v: &Value| -> Vec<Value> {
                    v.get(key).and_then(Value::as_array).into_iter().flatten()
                        .filter(|e| !piece_of(e)).cloned().collect()
                };
                let whole = pieces.iter().any(|p| p.section == key);
                if whole {
                    prop_assert_eq!(keep(&lj), keep(&oj));
                } else {
                    prop_assert_eq!(lj.get(key), oj.get(key));
                }
            }
            let epg_shared = pieces.iter().any(|p| p.section == "epg");
            if !epg_shared {
                prop_assert_eq!(lj.get("epg"), oj.get("epg"));
            }
            let settings_shared = pieces.iter().any(|p| p.section == "settings");
            if !settings_shared {
                prop_assert_eq!(lj.get("settings"), oj.get("settings"));
            }
            prop_assert_eq!(&out.cluster.as_ref().unwrap().id, "b");
            prop_assert_eq!(&out.cluster.as_ref().unwrap().nodes, &local.cluster.as_ref().unwrap().nodes);
        }

        /// Per-group lists: each node gets the documents of its own groups only.
        #[test]
        fn group_documents_reach_their_members_only(
            controller in arb_config("a"),
            local in arb_config("c"),
        ) {
            let mut controller = controller;
            {
                let cluster = controller.cluster.as_mut().unwrap();
                cluster.groups = vec![
                    ClusterGroup { id: "g1".to_owned(), nodes: vec!["a".to_owned(), "b".to_owned()], roles: Vec::new(), sync: Some(sync(&["streams:tag=news"], &[])) },
                    ClusterGroup { id: "g2".to_owned(), nodes: vec!["a".to_owned(), "c".to_owned()], roles: Vec::new(), sync: Some(sync(&["users"], &[])) },
                ];
            }
            let cluster = controller.cluster.clone().unwrap();
            let docs = extract(&controller, &node_pieces(&cluster, "a").unwrap());
            let out = overlay(&local, &Manifest::of(&cluster), &docs).unwrap();
            // c is in g2 only: users come from the controller, streams stay its own.
            prop_assert_eq!(&out.streams, &local.streams);
            prop_assert_eq!(&out.users, &controller.users);
        }
    }
}
