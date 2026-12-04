//! `stream.metadata`: the provisioning sources of type `metadata` (docs/hooks-stream-metadata.md).
//! A CMS or an EPG manager keeps the descriptive fields of existing streams in step: `name`,
//! `description`, `category`, `logo`, `tvg_id`, `service_name` and `provider`.
//!
//! The runner, the last good answer on disk, review and apply are those of `discover` sources
//! ([`super::run`] dispatches on the source type); this module holds what differs:
//!
//! - [`parse`]: the answer `{ "etag", "streams": { "<stream id>": { ... } } }`, checked field
//!   by field like a channel of `source.discover` (an entry that fails a check is skipped and
//!   counted).
//! - [`propose`]: `update` items only, limited to the owned `fields` and the covered streams.
//!   A stream id the answer names that is not covered is ignored and counted. It never adds,
//!   removes, enables or disables a stream and never touches inputs or outputs.
//! - [`owned_elsewhere`]: the precedence over `discover` sources: a field that a `metadata`
//!   source covering the stream owns is not updated by the `discover` source that made it.
//!
//! The fields are metadata: an applied proposal is an `update_meta` change that restarts
//! nothing (`service_name` and `provider` change the SDT live).

use std::collections::{BTreeMap, BTreeSet};

use gammity_config::model::{
    Config, MAX_PROVISION_CHANNELS, MetadataSource, ProvisionField, ProvisioningSource, Stream,
};
use serde_json::{Value, json};

use super::answer::{self, Answer, Parsed, Skipped};
use super::propose::{self, Action, Item, Proposal};

/// The fields a `metadata` source can own (`inputs` and `tags` are refused by validation and
/// ignored here).
fn ownable(field: ProvisionField) -> bool {
    ProvisionField::METADATA_DEFAULT.contains(&field)
}

/// The `discover` sources' template streams: provisioning never changes them.
fn templates(config: &Config) -> BTreeSet<&str> {
    config
        .provisioning
        .sources
        .iter()
        .filter_map(|s| match s {
            ProvisioningSource::Discover(d) => Some(d.template.as_str()),
            ProvisioningSource::Metadata(_) => None,
        })
        .collect()
}

/// Whether `source` covers `stream` (templates of `discover` sources aside): with an empty
/// `streams` list every stream that no `discover` source made, else the streams named by id or
/// by `tag:<tag>`.
fn selects(source: &MetadataSource, stream: &Stream) -> bool {
    if source.streams.is_empty() {
        return stream.provisioned.is_none();
    }
    source
        .streams
        .iter()
        .any(|selector| match selector.strip_prefix("tag:") {
            Some(tag) => stream.tags.iter().any(|t| t == tag),
            None => *selector == stream.id,
        })
}

/// The streams `source` covers, in config order.
#[must_use]
pub fn covered<'a>(config: &'a Config, source: &MetadataSource) -> Vec<&'a Stream> {
    let templates = templates(config);
    config
        .streams
        .iter()
        .filter(|s| !templates.contains(s.id.as_str()) && selects(source, s))
        .collect()
}

/// The fields of `stream` that an enabled `metadata` source covering it owns: a `discover`
/// source leaves them alone on later runs (the `metadata` source takes precedence).
#[must_use]
pub fn owned_elsewhere(config: &Config, stream: &Stream) -> BTreeSet<ProvisionField> {
    let mut out = BTreeSet::new();
    if templates(config).contains(stream.id.as_str()) {
        return out;
    }
    for source in &config.provisioning.sources {
        if let ProvisioningSource::Metadata(m) = source
            && m.enabled
            && selects(m, stream)
        {
            out.extend(m.fields().into_iter().filter(|f| ownable(*f)));
        }
    }
    out
}

/// The request fields of `stream.metadata` (the common fields are added by the caller):
/// `source`, `params`, `etag` and the covered `streams` with `id`, `name`, `tags`, `tvg_id`.
#[must_use]
pub fn request_fields(config: &Config, source: &MetadataSource, etag: Option<&str>) -> Value {
    let streams: Vec<Value> = covered(config, source)
        .into_iter()
        .map(|s| {
            json!({
                "id": s.id,
                "name": s.name,
                "tags": s.tags,
                "tvg_id": s.tvg_id,
            })
        })
        .collect();
    json!({
        "source": source.id,
        "params": source.params,
        "etag": etag,
        "streams": streams,
    })
}

/// Parses and checks the answer of a `stream.metadata` hook. Each entry of `streams` becomes
/// a channel whose key is the stream id; only the seven descriptive fields are read. Whether
/// a stream id is covered is judged by [`propose`] (against the config of the moment).
///
/// # Errors
///
/// A message when the answer as a whole is unusable: more than 8 MiB, not a JSON object, a
/// top-level field of the wrong type, no `streams` object, or more than 20000 entries.
pub fn parse(bytes: &[u8]) -> Result<Parsed, String> {
    if bytes.len() > answer::MAX_ANSWER_BYTES {
        return Err(format!(
            "the answer is larger than {} MiB",
            answer::MAX_ANSWER_BYTES / (1024 * 1024)
        ));
    }
    if bytes.iter().all(u8::is_ascii_whitespace) {
        return Ok(Parsed::Unchanged);
    }
    let value: Value =
        serde_json::from_slice(bytes).map_err(|_| "the answer is not valid JSON".to_owned())?;
    let Value::Object(map) = value else {
        return Err("the answer must be a JSON object".to_owned());
    };
    if answer::flag(&map, "unchanged")? {
        return Ok(Parsed::Unchanged);
    }
    let etag = answer::etag_of(&map)?;
    let entries = match map.get("streams") {
        Some(Value::Object(entries)) => entries,
        Some(_) => return Err("`streams` must be an object keyed by stream id".to_owned()),
        None => return Err("`streams` is missing".to_owned()),
    };
    if entries.len() > MAX_PROVISION_CHANNELS as usize {
        return Err(format!(
            "the answer lists more than {MAX_PROVISION_CHANNELS} streams"
        ));
    }
    let mut channels = Vec::with_capacity(entries.len());
    let mut skipped = Skipped::default();
    for (id, raw) in entries {
        let checked = if answer::valid_key(id) {
            answer::descriptive(raw, id).map_err(|why| (Some(id.clone()), why))
        } else {
            Err((None, "is not a valid stream id".to_owned()))
        };
        match checked {
            Ok(channel) => channels.push(channel),
            Err((key, reason)) => {
                skipped.count += 1;
                skipped.first_reason.get_or_insert_with(|| match &key {
                    Some(id) => format!("stream {id:?}: {reason}"),
                    None => format!("an entry {reason}"),
                });
                if let Some(key) = key {
                    skipped.keys.insert(key);
                }
            }
        }
    }
    Ok(Parsed::Answer(Answer {
        etag,
        // A metadata answer never judges a stream gone.
        complete: false,
        confirm_empty: false,
        channels,
        skipped,
    }))
}

/// Turns the running config, a `metadata` source and its last good answer into a proposal:
/// one `update` item per covered stream whose owned fields the answer changes. A field or a
/// stream the answer leaves out is left alone; a stream id that is not covered is counted in
/// [`Proposal::unknown`] and ignored.
#[must_use]
pub fn propose(config: &Config, source: &MetadataSource, answer: &Answer) -> Proposal {
    let mut proposal = Proposal {
        source: source.id.clone(),
        metadata: true,
        ..Proposal::default()
    };
    if !source.enabled {
        return proposal;
    }
    let covered = covered(config, source);
    proposal.managed = covered.len();
    let fields: Vec<ProvisionField> = source
        .fields()
        .into_iter()
        .filter(|f| ownable(*f))
        .collect();
    let by_id: BTreeMap<&str, &answer::Channel> = answer
        .channels
        .iter()
        .map(|c| (c.key.as_str(), c))
        .collect();
    let ids: BTreeSet<&str> = covered.iter().map(|s| s.id.as_str()).collect();
    for channel in &answer.channels {
        if !ids.contains(channel.key.as_str()) {
            proposal.unknown += 1;
            proposal
                .first_unknown
                .get_or_insert_with(|| channel.key.clone());
        }
    }
    for stream in covered {
        let Some(channel) = by_id.get(stream.id.as_str()) else {
            continue;
        };
        let values: Vec<_> = propose::owned_values(channel, &fields)
            .into_iter()
            .filter(|v| !v.is_set(stream))
            .collect();
        if values.is_empty() {
            continue;
        }
        proposal.items.push(Item {
            key: stream.id.clone(),
            action: Action::Update,
            stream: stream.id.clone(),
            changes: values.iter().map(|v| v.path().to_owned()).collect(),
            problems: Vec::new(),
            new_stream: None,
            values,
        });
    }
    proposal
}

/// Why an automatic apply of a `metadata` proposal must wait for review; `None`: it may go.
/// There is nothing to guard but validation: these fields cannot start, stop or restart a
/// stream.
#[must_use]
pub fn held_reason(proposal: &Proposal) -> Option<String> {
    if let Some(error) = &proposal.error {
        return Some(error.clone());
    }
    let bad: Vec<&Item> = proposal
        .items
        .iter()
        .filter(|i| !i.problems.is_empty())
        .collect();
    bad.first().map(|first| {
        format!(
            "{} item(s) cannot be applied; the first, stream {:?}: {}",
            bad.len(),
            first.stream,
            first.problems.join("; ")
        )
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn config(sources: &Value) -> Config {
        serde_json::from_value(json!({
            "version": 1,
            "hooks": { "endpoints": [
                { "type": "stream_metadata", "id": "cms", "url": "https://cms.example.net/m" },
                { "type": "source_discover", "id": "channels", "url": "https://hook.example.net/d" }
            ] },
            "provisioning": { "sources": sources },
            "streams": [
                { "id": "news", "name": "News", "tags": ["fta"], "inputs": [] },
                { "id": "sport", "name": "Sport", "inputs": [] },
                { "id": "tpl", "enabled": false, "inputs": [] },
                { "id": "a-movies", "name": "Movies", "inputs": [],
                  "provisioned": { "source": "prov", "key": "movies" } }
            ]
        }))
        .expect("config")
    }

    fn metadata(config: &Config) -> &MetadataSource {
        config
            .provisioning
            .sources
            .iter()
            .find_map(|s| match s {
                ProvisioningSource::Metadata(m) => Some(m),
                ProvisioningSource::Discover(_) => None,
            })
            .expect("metadata source")
    }

    fn answer_of(body: &Value) -> Answer {
        match parse(body.to_string().as_bytes()).expect("parsed") {
            Parsed::Answer(a) => a,
            Parsed::Unchanged => panic!("unchanged"),
        }
    }

    #[test]
    fn coverage_follows_the_selector_and_spares_templates_and_discovered_streams() {
        let all = config(&json!([
            { "type": "discover", "id": "prov", "hook": "channels", "template": "tpl" },
            { "type": "metadata", "id": "m", "hook": "cms" }
        ]));
        let ids: Vec<&str> = covered(&all, metadata(&all))
            .iter()
            .map(|s| s.id.as_str())
            .collect();
        assert_eq!(ids, ["news", "sport"]);
        let named = config(&json!([
            { "type": "discover", "id": "prov", "hook": "channels", "template": "tpl" },
            { "type": "metadata", "id": "m", "hook": "cms",
              "streams": ["tag:fta", "a-movies", "tpl"] }
        ]));
        let ids: Vec<&str> = covered(&named, metadata(&named))
            .iter()
            .map(|s| s.id.as_str())
            .collect();
        assert_eq!(ids, ["news", "a-movies"]);
        let fields = request_fields(&named, metadata(&named), Some("v1"));
        assert_eq!(fields["etag"], "v1");
        assert_eq!(fields["streams"][0]["id"], "news");
        assert_eq!(fields["streams"][0]["tags"], json!(["fta"]));
        assert_eq!(fields["streams"][1]["id"], "a-movies");
    }

    #[test]
    fn only_owned_fields_of_covered_streams_are_updated() {
        let c = config(&json!([
            { "type": "metadata", "id": "m", "hook": "cms", "fields": ["name", "service_name"] }
        ]));
        let answer = answer_of(&json!({ "etag": "e1", "streams": {
            "news": { "name": "Example News", "category": "News", "service_name": "News HD" },
            "sport": { "name": "Sport" },
            "ghost": { "name": "Nobody" },
            "a-movies": { "name": "Movies 2" }
        } }));
        assert_eq!(answer.etag.as_deref(), Some("e1"));
        let p = propose(&c, metadata(&c), &answer);
        assert!(p.metadata);
        // `news`, `sport` and `tpl` (no discover source here, so it is no template).
        assert_eq!(p.managed, 3);
        assert_eq!(p.items.len(), 1, "{:?}", p.items);
        let item = &p.items[0];
        assert_eq!(item.action, Action::Update);
        assert_eq!(item.stream, "news");
        assert_eq!(item.changes, ["name", "processing.service.name"]);
        // `ghost` does not exist, `a-movies` is a discovered stream the source does not name.
        assert_eq!(p.unknown, 2);
        assert_eq!(p.first_unknown.as_deref(), Some("ghost"));

        let mut draft = c.clone();
        propose::apply(&mut draft, &p, None);
        let news = draft.stream("news").expect("news");
        assert_eq!(news.name.as_deref(), Some("Example News"));
        assert_eq!(news.category, None);
        assert_eq!(news.processing.service.name.as_deref(), Some("News HD"));
        assert_eq!(draft.streams.len(), c.streams.len());
        assert!(propose(&draft, metadata(&draft), &answer).is_empty());
    }

    #[test]
    fn a_bad_entry_is_skipped_and_counted() {
        let answer = answer_of(&json!({ "streams": {
            "news": { "logo": "ftp://img.example.net/n.png" },
            "sport": { "name": "${env:SECRET}" },
            "Bad Id": { "name": "x" },
            "ok": { "name": "Fine" }
        } }));
        assert_eq!(answer.channels.len(), 1);
        assert_eq!(answer.skipped.count, 3);
        assert!(parse(b"{\"streams\": []}").is_err());
        assert!(parse(b"{}").is_err());
        assert_eq!(parse(b"{\"unchanged\": true}"), Ok(Parsed::Unchanged));
        assert_eq!(parse(b"  "), Ok(Parsed::Unchanged));
    }

    #[test]
    fn a_metadata_source_takes_precedence_over_discover_for_shared_fields() {
        let c = config(&json!([
            { "type": "discover", "id": "prov", "hook": "channels", "template": "tpl",
              "id_prefix": "a-", "fields": ["name", "category"] },
            { "type": "metadata", "id": "m", "hook": "cms", "streams": ["a-movies"],
              "fields": ["name"] }
        ]));
        let movies = c.stream("a-movies").expect("stream");
        assert_eq!(
            owned_elsewhere(&c, movies),
            BTreeSet::from([ProvisionField::Name])
        );
        let discover = match &c.provisioning.sources[0] {
            ProvisioningSource::Discover(d) => d.clone(),
            ProvisioningSource::Metadata(_) => panic!("discover"),
        };
        let body = json!({ "complete": true, "channels": [
            { "key": "movies", "name": "Provider Movies", "category": "Film" }
        ] })
        .to_string();
        let Ok(Parsed::Answer(list)) = answer::parse(body.as_bytes(), &c, &discover) else {
            panic!("discover answer");
        };
        let p = propose::propose(&c, &discover, &list);
        assert_eq!(p.items.len(), 1);
        // The name belongs to the metadata source; the category is still the provider's.
        assert_eq!(p.items[0].changes, ["category"]);
    }

    #[test]
    fn a_disabled_source_proposes_nothing() {
        let c = config(&json!([
            { "type": "metadata", "id": "m", "hook": "cms", "enabled": false }
        ]));
        let answer = answer_of(&json!({ "streams": { "news": { "name": "Other" } } }));
        assert!(propose(&c, metadata(&c), &answer).is_empty());
        assert!(owned_elsewhere(&c, c.stream("news").expect("news")).is_empty());
    }
}
