//! From (config, source, answer) to a proposal, and from a proposal to a changed config draft
//! (docs/hooks-source-discover.md, "Proposals").
//!
//! Both are pure and deterministic. A stream is only ever touched when its `provisioned`
//! marker names this source; the template is never changed; an operator's changes to fields
//! the source does not own survive every run.

use std::collections::BTreeSet;

use gammity_config::model::{
    Config, DiscoverSource, Input, ProvisionField, ProvisionOnMissing, Provisioned, Stream,
};

use super::answer::{Answer, Channel};

/// What a proposal does to one stream.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Action {
    /// Make a new stream from the template.
    Add,
    /// Change owned fields of a stream.
    Update,
    /// Disable a stream whose channel is gone and mark it `provisioned.missing`.
    Disable,
    /// Enable a stream whose channel returned (and update its owned fields).
    Enable,
    /// Remove a stream whose channel is gone.
    Remove,
}

impl Action {
    /// The name in the API.
    #[must_use]
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Add => "add",
            Self::Update => "update",
            Self::Disable => "disable",
            Self::Enable => "enable",
            Self::Remove => "remove",
        }
    }
}

/// One new value of an owned field.
#[derive(Debug, Clone, PartialEq)]
pub(crate) enum FieldValue {
    Name(String),
    Category(String),
    Logo(String),
    TvgId(String),
    Description(String),
    Tags(Vec<String>),
    Inputs(Vec<Input>),
    ServiceName(String),
    Provider(String),
}

impl FieldValue {
    /// The field of `fields` this value belongs to.
    pub(crate) fn field(&self) -> ProvisionField {
        match self {
            Self::Name(_) => ProvisionField::Name,
            Self::Category(_) => ProvisionField::Category,
            Self::Logo(_) => ProvisionField::Logo,
            Self::TvgId(_) => ProvisionField::TvgId,
            Self::Description(_) => ProvisionField::Description,
            Self::Tags(_) => ProvisionField::Tags,
            Self::Inputs(_) => ProvisionField::Inputs,
            Self::ServiceName(_) => ProvisionField::ServiceName,
            Self::Provider(_) => ProvisionField::Provider,
        }
    }

    /// The path of the field in the stream.
    pub(crate) fn path(&self) -> &'static str {
        match self {
            Self::Name(_) => "name",
            Self::Category(_) => "category",
            Self::Logo(_) => "logo",
            Self::TvgId(_) => "tvg_id",
            Self::Description(_) => "description",
            Self::Tags(_) => "tags",
            Self::Inputs(_) => "inputs",
            Self::ServiceName(_) => "processing.service.name",
            Self::Provider(_) => "processing.service.provider",
        }
    }

    fn set(&self, s: &mut Stream) {
        match self {
            Self::Name(v) => s.name = Some(v.clone()),
            Self::Category(v) => s.category = Some(v.clone()),
            Self::Logo(v) => s.logo = Some(v.clone()),
            Self::TvgId(v) => s.tvg_id = Some(v.clone()),
            Self::Description(v) => s.description = Some(v.clone()),
            Self::Tags(v) => s.tags.clone_from(v),
            Self::Inputs(v) => s.inputs.clone_from(v),
            Self::ServiceName(v) => s.processing.service.name = Some(v.clone()),
            Self::Provider(v) => s.processing.service.provider = Some(v.clone()),
        }
    }

    /// Whether the stream already has this value.
    pub(crate) fn is_set(&self, s: &Stream) -> bool {
        match self {
            Self::Name(v) => s.name.as_deref() == Some(v),
            Self::Category(v) => s.category.as_deref() == Some(v),
            Self::Logo(v) => s.logo.as_deref() == Some(v),
            Self::TvgId(v) => s.tvg_id.as_deref() == Some(v),
            Self::Description(v) => s.description.as_deref() == Some(v),
            Self::Tags(v) => &s.tags == v,
            Self::Inputs(v) => &s.inputs == v,
            Self::ServiceName(v) => s.processing.service.name.as_deref() == Some(v),
            Self::Provider(v) => s.processing.service.provider.as_deref() == Some(v),
        }
    }
}

/// One item of a proposal: one channel and what happens to its stream.
#[derive(Debug, Clone, PartialEq)]
pub struct Item {
    /// The channel key at the provider.
    pub key: String,
    /// What happens.
    pub action: Action,
    /// The stream id (for `add` the id the new stream gets).
    pub stream: String,
    /// The paths that change (`name`, `inputs`, `enabled`, `provisioned.missing`, ...); empty
    /// for `add` and `remove`.
    pub changes: Vec<String>,
    /// Why the item cannot be applied: set here for a `remove` of a channel whose marker more
    /// than one stream carries; the apply path adds the problems of the validation of the
    /// resulting config. An item with problems is never applied.
    pub problems: Vec<String>,
    /// The new stream of an `add`.
    pub(crate) new_stream: Option<Box<Stream>>,
    /// The new field values of an `add` (already in `new_stream`), `update` or `enable`.
    pub(crate) values: Vec<FieldValue>,
}

/// The proposal of one source: the items, in a stable order (the answer's order, then the
/// streams of gone channels in config order).
#[derive(Debug, Clone, PartialEq, Default)]
pub struct Proposal {
    /// The source id.
    pub source: String,
    /// The items.
    pub items: Vec<Item>,
    /// Set when the whole run is refused and `items` is empty: an empty answer for a source
    /// that manages streams without `confirm_empty`, or a template that does not exist.
    pub error: Option<String>,
    /// How many streams carry this source's marker (a `metadata` source: how many streams
    /// it covers).
    pub managed: usize,
    /// The proposal of a `metadata` source: its items name streams by id (the `key` is the
    /// stream id) and are `update` items only.
    pub metadata: bool,
    /// A `metadata` source: how many stream ids of the answer are not covered (no such
    /// stream, or one the source does not cover). They are ignored.
    pub unknown: usize,
    /// The first of them.
    pub first_unknown: Option<String>,
}

impl Proposal {
    /// Whether nothing would change.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.items.is_empty()
    }

    /// The number of items with `action`.
    #[must_use]
    pub fn count(&self, action: Action) -> usize {
        self.items.iter().filter(|i| i.action == action).count()
    }

    /// The share of the managed streams that this proposal disables or removes, in percent
    /// (rounded up); the figure `max_missing_pct` guards.
    #[must_use]
    pub fn missing_pct(&self) -> u32 {
        if self.managed == 0 {
            return 0;
        }
        let gone = self.count(Action::Disable) + self.count(Action::Remove);
        u32::try_from((gone * 100).div_ceil(self.managed)).unwrap_or(u32::MAX)
    }
}

/// The keys of the streams of `source`: what the request calls `known`.
#[must_use]
pub fn known_keys(config: &Config, source: &DiscoverSource) -> Vec<String> {
    config
        .streams
        .iter()
        .filter_map(|s| s.provisioned.as_ref())
        .filter(|p| p.source == source.id)
        .map(|p| p.key.clone())
        .collect()
}

/// Turns the running config, a source and its last good answer into a proposal.
///
/// Rules: a channel without a stream of this source becomes an `add` (a copy of the template);
/// a channel with one gets its owned fields compared (`update`); a stream that was marked
/// `missing` and whose channel is back becomes `enable`; with a `complete` answer a stream
/// whose channel is absent follows `on_missing`. Keys on `ignore` are never touched, a skipped
/// channel (it failed a check) leaves its stream as it is. An empty answer for a source that
/// manages streams is refused unless it says `confirm_empty`.
#[must_use]
pub fn propose(config: &Config, source: &DiscoverSource, answer: &Answer) -> Proposal {
    let mut proposal = Proposal {
        source: source.id.clone(),
        ..Proposal::default()
    };
    if !source.enabled {
        return proposal;
    }
    let marked = |s: &Stream| {
        s.provisioned
            .as_ref()
            .is_some_and(|p| p.source == source.id)
    };
    proposal.managed = config.streams.iter().filter(|s| marked(s)).count();
    let ignored: BTreeSet<&str> = source.ignore.iter().map(String::as_str).collect();

    if answer.channels.is_empty() && proposal.managed > 0 && !answer.confirm_empty {
        proposal.error = Some(format!(
            "the answer lists no usable channels ({} skipped) while this source manages {} \
             streams: the provider has to say confirm_empty to empty it",
            answer.skipped.count, proposal.managed
        ));
        return proposal;
    }
    let Some(template) = config.stream(&source.template) else {
        proposal.error = Some(format!(
            "template stream {:?} does not exist",
            source.template
        ));
        return proposal;
    };

    let fields = source.fields();
    let prefix = source.id_prefix();
    let mut used: BTreeSet<String> = config.streams.iter().map(|s| s.id.clone()).collect();
    let find = |key: &str| {
        config.streams.iter().find(|s| {
            s.provisioned
                .as_ref()
                .is_some_and(|p| p.source == source.id && p.key == key)
        })
    };

    for channel in &answer.channels {
        if ignored.contains(channel.key.as_str()) {
            continue;
        }
        let mut values = owned_values(channel, &fields);
        match find(&channel.key) {
            None => {
                let id = free_id(&prefix, &channel.key, &used);
                used.insert(id.clone());
                let mut stream = template.clone();
                stream.id.clone_from(&id);
                stream.enabled = true;
                stream.provisioned = Some(Provisioned {
                    source: source.id.clone(),
                    key: channel.key.clone(),
                    missing: false,
                });
                for v in &values {
                    v.set(&mut stream);
                }
                proposal.items.push(Item {
                    key: channel.key.clone(),
                    action: Action::Add,
                    stream: id,
                    changes: Vec::new(),
                    problems: Vec::new(),
                    new_stream: Some(Box::new(stream)),
                    values,
                });
            }
            Some(stream) => {
                // A field that a `metadata` source covering this stream owns is kept in step
                // by that source, not by this one (this one only sets it on `add`).
                let shadowed = super::metadata::owned_elsewhere(config, stream);
                values.retain(|v| !shadowed.contains(&v.field()));
                let returned = stream.provisioned.as_ref().is_some_and(|p| p.missing);
                let values: Vec<FieldValue> =
                    values.into_iter().filter(|v| !v.is_set(stream)).collect();
                let mut changes: Vec<String> = values.iter().map(|v| v.path().to_owned()).collect();
                let action = if returned {
                    changes.insert(0, "enabled".to_owned());
                    changes.insert(1, "provisioned.missing".to_owned());
                    Action::Enable
                } else if values.is_empty() {
                    continue;
                } else {
                    Action::Update
                };
                proposal.items.push(Item {
                    key: channel.key.clone(),
                    action,
                    stream: stream.id.clone(),
                    changes,
                    problems: Vec::new(),
                    new_stream: None,
                    values,
                });
            }
        }
    }

    if answer.complete && source.on_missing != ProvisionOnMissing::Keep {
        let present: BTreeSet<&str> = answer
            .channels
            .iter()
            .map(|c| c.key.as_str())
            .chain(answer.skipped.keys.iter().map(String::as_str))
            .chain(ignored.iter().copied())
            .collect();
        let mut seen: BTreeSet<&str> = BTreeSet::new();
        for stream in config.streams.iter().filter(|s| marked(s)) {
            let Some(p) = &stream.provisioned else {
                continue;
            };
            // Two streams with one marker: only the first is managed.
            if present.contains(p.key.as_str()) || !seen.insert(p.key.as_str()) {
                continue;
            }
            let mut problems = Vec::new();
            let (action, changes) = match source.on_missing {
                ProvisionOnMissing::Remove => {
                    let copies = config
                        .streams
                        .iter()
                        .filter(|s| {
                            s.provisioned
                                .as_ref()
                                .is_some_and(|q| q.source == source.id && q.key == p.key)
                        })
                        .count();
                    if copies > 1 {
                        // A copy an operator made keeps the marker; deleting the "wrong" one
                        // of them must not happen silently.
                        problems.push(format!(
                            "{copies} streams carry the marker of this channel; nothing is \
                             removed until only one does"
                        ));
                    }
                    (Action::Remove, Vec::new())
                }
                _ if stream.enabled => (
                    Action::Disable,
                    vec!["enabled".to_owned(), "provisioned.missing".to_owned()],
                ),
                // Already disabled: by us (marked) or by the operator (left alone).
                _ => continue,
            };
            proposal.items.push(Item {
                key: p.key.clone(),
                action,
                stream: stream.id.clone(),
                changes,
                problems,
                new_stream: None,
                values: Vec::new(),
            });
        }
    }
    proposal
}

/// The values of the owned fields that the channel carries.
pub(crate) fn owned_values(channel: &Channel, fields: &[ProvisionField]) -> Vec<FieldValue> {
    let mut out = Vec::new();
    for field in fields {
        let value = match field {
            ProvisionField::Name => channel.name.clone().map(FieldValue::Name),
            ProvisionField::Category => channel.category.clone().map(FieldValue::Category),
            ProvisionField::Logo => channel.logo.clone().map(FieldValue::Logo),
            ProvisionField::TvgId => channel.tvg_id.clone().map(FieldValue::TvgId),
            ProvisionField::Description => channel.description.clone().map(FieldValue::Description),
            ProvisionField::Tags => channel.tags.clone().map(FieldValue::Tags),
            ProvisionField::Inputs => channel.inputs.clone().map(FieldValue::Inputs),
            ProvisionField::ServiceName => {
                channel.service_name.clone().map(FieldValue::ServiceName)
            }
            ProvisionField::Provider => channel.provider.clone().map(FieldValue::Provider),
        };
        out.extend(value);
    }
    out
}

/// The id of a new stream: the prefix and the key in lower case (a `.` becomes `_`), cut to 64
/// characters. When the id is taken by any stream (or an earlier item), `-2`, `-3`, ... is
/// appended until it is free.
fn free_id(prefix: &str, key: &str, used: &BTreeSet<String>) -> String {
    let base: String = format!("{prefix}{}", key.to_ascii_lowercase().replace('.', "_"))
        .chars()
        .take(64)
        .collect();
    if !used.contains(&base) {
        return base;
    }
    (2..)
        .map(|n| {
            let suffix = format!("-{n}");
            let head: String = base.chars().take(64 - suffix.len()).collect();
            format!("{head}{suffix}")
        })
        .find(|id| !used.contains(id))
        .unwrap_or(base)
}

/// Applies the items of `proposal` to a config draft: only those whose key is in `keys` (all
/// of them for `None`), never one with problems. A stream is found by its marker, not its id;
/// an `add` is skipped when a stream of that channel (or one with that id) exists by now, so
/// a draft that changed meanwhile is never overwritten.
pub fn apply(draft: &mut Config, proposal: &Proposal, keys: Option<&[String]>) {
    let source = proposal.source.as_str();
    let of_channel = |s: &Stream, key: &str| {
        s.provisioned
            .as_ref()
            .is_some_and(|p| p.source == source && p.key == key)
    };
    for item in &proposal.items {
        if !item.problems.is_empty() || keys.is_some_and(|k| !k.contains(&item.key)) {
            continue;
        }
        match item.action {
            Action::Add => {
                let Some(stream) = &item.new_stream else {
                    continue;
                };
                if draft
                    .streams
                    .iter()
                    .any(|s| of_channel(s, &item.key) || s.id == stream.id)
                {
                    continue;
                }
                draft.streams.push((**stream).clone());
            }
            // Only the first stream with the marker is managed (as in `propose`).
            Action::Remove => {
                if let Some(at) = draft.streams.iter().position(|s| of_channel(s, &item.key)) {
                    draft.streams.remove(at);
                }
            }
            Action::Update | Action::Enable | Action::Disable => {
                // A `metadata` proposal names its streams by id.
                let found = if proposal.metadata {
                    draft.streams.iter_mut().find(|s| s.id == item.stream)
                } else {
                    draft.streams.iter_mut().find(|s| of_channel(s, &item.key))
                };
                let Some(stream) = found else {
                    continue;
                };
                for v in &item.values {
                    v.set(stream);
                }
                match item.action {
                    Action::Enable => {
                        stream.enabled = true;
                        if let Some(p) = &mut stream.provisioned {
                            p.missing = false;
                        }
                    }
                    Action::Disable => {
                        stream.enabled = false;
                        if let Some(p) = &mut stream.provisioned {
                            p.missing = true;
                        }
                    }
                    _ => {}
                }
            }
        }
    }
}
