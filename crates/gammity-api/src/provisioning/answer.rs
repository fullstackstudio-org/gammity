//! The answer of a `source.discover` hook, parsed and checked (docs/hooks-source-discover.md).
//!
//! Pure: bytes and the config in, a checked channel list out. A channel that fails a check is
//! skipped and counted with the first reason; it never fails the run. Only a broken answer as
//! a whole (not JSON, too large, too many channels) is an error.

use std::collections::{BTreeMap, BTreeSet};
use std::net::IpAddr;

use gammity_config::model::{
    Config, DiscoverSource, HookEndpoint, Input, InputGuard, RtmpMode, SrtMode,
};
use gammity_core::{AddressGuard, ResolveKind};
use serde_json::{Map, Value};

use crate::hooks::resolve::{HostOf, HostPatterns, check_input_url, check_udp_address};

/// Largest answer, in bytes.
pub const MAX_ANSWER_BYTES: usize = 8 * 1024 * 1024;
/// Most inputs of one channel.
pub const MAX_INPUTS: usize = 16;
/// Longest `name`, `category`, `tvg_id`, `service_name`, `provider` and `etag`.
pub const MAX_TEXT_LEN: usize = 256;
/// Longest `description`.
pub const MAX_DESCRIPTION_LEN: usize = 2048;
/// Longest `logo` URL.
pub const MAX_LOGO_LEN: usize = 2048;
/// Most tags of one channel.
pub const MAX_TAGS: usize = 16;
/// Longest tag.
pub const MAX_TAG_LEN: usize = 64;

/// A parsed answer.
#[derive(Debug, Clone, PartialEq)]
pub enum Parsed {
    /// `{ "unchanged": true }`, `204` or empty output: keep the last answer.
    Unchanged,
    /// A new answer.
    Answer(Answer),
}

/// A new answer: the channels that passed every check, and what was skipped.
#[derive(Debug, Clone, PartialEq)]
pub struct Answer {
    /// The provider's version of the list, if it sent one (sent back as `etag`).
    pub etag: Option<String>,
    /// Whether the list is the whole list: only then is a channel that is absent judged gone.
    pub complete: bool,
    /// The provider confirms that an empty list is intended.
    pub confirm_empty: bool,
    /// The channels that passed, in the order of the answer.
    pub channels: Vec<Channel>,
    /// The channels that did not.
    pub skipped: Skipped,
}

/// The channels of an answer that failed a check.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct Skipped {
    /// How many channels were skipped.
    pub count: usize,
    /// Why the first one was skipped (never an address).
    pub first_reason: Option<String>,
    /// The keys of skipped channels that had a valid key. Such a channel is still at the
    /// provider, so its stream is not judged missing, only left as it is.
    pub keys: BTreeSet<String>,
}

/// One channel of the answer. A field that is `None` is not carried: provisioning leaves it
/// alone.
#[derive(Debug, Clone, PartialEq, Default)]
pub struct Channel {
    /// The identity of the channel at the provider.
    pub key: String,
    /// Display name.
    pub name: Option<String>,
    /// Category (group).
    pub category: Option<String>,
    /// Logo, an `http(s)` URL.
    pub logo: Option<String>,
    /// Channel id in M3U playlists.
    pub tvg_id: Option<String>,
    /// Description.
    pub description: Option<String>,
    /// Tags.
    pub tags: Option<Vec<String>>,
    /// Service name for the SDT.
    pub service_name: Option<String>,
    /// Provider name for the SDT.
    pub provider: Option<String>,
    /// The inputs (never empty when carried).
    pub inputs: Option<Vec<Input>>,
}

/// Whether `key` is a channel key: `^[A-Za-z0-9][A-Za-z0-9._-]{0,63}$`.
#[must_use]
pub fn valid_key(key: &str) -> bool {
    let mut chars = key.chars();
    matches!(chars.next(), Some(c) if c.is_ascii_alphanumeric())
        && key.len() <= 64
        && chars.all(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '_' | '-'))
}

/// Parses and checks the answer of the hook of `source`.
///
/// # Errors
///
/// A message when the answer as a whole is unusable: more than 8 MiB, not a JSON object, a
/// top-level field of the wrong type, no `channels`, or more than `max_channels` of them.
pub fn parse(bytes: &[u8], config: &Config, source: &DiscoverSource) -> Result<Parsed, String> {
    if bytes.len() > MAX_ANSWER_BYTES {
        return Err(format!(
            "the answer is larger than {} MiB",
            MAX_ANSWER_BYTES / (1024 * 1024)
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
    if flag(&map, "unchanged")? {
        return Ok(Parsed::Unchanged);
    }
    let etag = etag_of(&map)?;
    let complete = flag(&map, "complete")?;
    let confirm_empty = flag(&map, "confirm_empty")?;
    let list = match map.get("channels") {
        Some(Value::Array(list)) => list,
        Some(_) => return Err("`channels` must be a list".to_owned()),
        None => return Err("`channels` is missing".to_owned()),
    };
    if list.len() > source.max_channels as usize {
        return Err(format!(
            "the answer lists more than max_channels ({}) channels",
            source.max_channels
        ));
    }
    let rules = InputRules {
        allowed_hosts: allowed_hosts_of(config, source),
        template: TemplateSets::of(config, source),
    };
    let mut channels = Vec::new();
    let mut skipped = Skipped::default();
    let mut seen: BTreeSet<String> = BTreeSet::new();
    for (i, raw) in list.iter().enumerate() {
        match check_channel(raw, config, &rules, &mut seen) {
            Ok(channel) => channels.push(channel),
            Err((key, reason)) => {
                skipped.count += 1;
                if let Some(key) = key {
                    skipped.keys.insert(key);
                }
                skipped.first_reason.get_or_insert_with(|| {
                    match raw
                        .get("key")
                        .and_then(Value::as_str)
                        .filter(|k| valid_key(k))
                    {
                        Some(key) => format!("channel {key:?}: {reason}"),
                        None => format!("channel #{}: {reason}", i + 1),
                    }
                });
            }
        }
    }
    Ok(Parsed::Answer(Answer {
        etag,
        complete,
        confirm_empty,
        channels,
        skipped,
    }))
}

/// The `allowed_hosts` of the hook endpoint of `source` (empty when it has none).
#[must_use]
pub(crate) fn allowed_hosts_of<'a>(config: &'a Config, source: &DiscoverSource) -> &'a [String] {
    config
        .hooks
        .endpoints
        .iter()
        .find(|e| e.id() == source.hook)
        .map(HookEndpoint::allowed_hosts)
        .unwrap_or_default()
}

/// The `etag` of an answer: absent, `null` or a string of at most [`MAX_TEXT_LEN`]
/// characters without a `${...}` reference.
pub(crate) fn etag_of(map: &Map<String, Value>) -> Result<Option<String>, String> {
    match map.get("etag") {
        None | Some(Value::Null) => Ok(None),
        Some(Value::String(s)) if s.contains("${") => {
            Err("`etag` may not contain a `${...}` reference".to_owned())
        }
        Some(Value::String(s)) if s.len() <= MAX_TEXT_LEN => Ok(Some(s.clone())),
        Some(_) => Err(format!(
            "`etag` must be a string of at most {MAX_TEXT_LEN} characters"
        )),
    }
}

/// What the inputs of an answer are checked against.
struct InputRules<'a> {
    /// The `allowed_hosts` of the source's hook endpoint.
    allowed_hosts: &'a [String],
    /// The sensitive fields the template's inputs set.
    template: TemplateSets,
}

/// The sensitive input fields that an answer may only set when an input of the source's
/// template sets them too: the operator chose them for this source, the provider did not.
#[derive(Debug, Clone, Copy, Default)]
struct TemplateSets {
    /// `tls_verify: false` (http, rtsp).
    tls_off: bool,
    /// `descramble`.
    descramble: bool,
    /// `interface` (udp, srt).
    interface: bool,
    /// `source` (udp, source-specific multicast).
    source: bool,
}

impl TemplateSets {
    fn of(config: &Config, source: &DiscoverSource) -> Self {
        let mut sets = Self::default();
        let Some(template) = config.stream(&source.template) else {
            return sets;
        };
        for input in &template.inputs {
            let f = sensitive_fields(input);
            sets.tls_off |= f.tls_off;
            sets.descramble |= f.descramble;
            sets.interface |= f.interface;
            sets.source |= f.source;
        }
        sets
    }
}

/// The sensitive fields `input` sets.
fn sensitive_fields(input: &Input) -> TemplateSets {
    let (tls_off, interface, source) = match input {
        Input::Http(i) => (!i.tls_verify, false, false),
        Input::Rtsp(i) => (!i.tls_verify, false, false),
        Input::Udp(i) => (false, i.interface.is_some(), i.source.is_some()),
        Input::Srt(i) => (
            false,
            i.interface.is_some() || i.paths.iter().any(|p| p.interface.is_some()),
            false,
        ),
        _ => (false, false, false),
    };
    TemplateSets {
        tls_off,
        descramble: input.descramble().is_some(),
        interface,
        source,
    }
}

/// Refuses the sensitive fields of an input from an answer that the template does not set
/// (the message names the field, never its value).
fn check_sensitive(input: &Input, template: TemplateSets, what: &str) -> Result<(), String> {
    let f = sensitive_fields(input);
    let refused = [
        (f.tls_off && !template.tls_off, "tls_verify", "turn off"),
        (f.descramble && !template.descramble, "descramble", "set"),
        (f.interface && !template.interface, "interface", "set"),
        (f.source && !template.source, "source", "set"),
    ];
    match refused.into_iter().find(|(r, ..)| *r) {
        Some((_, field, verb)) => Err(format!(
            "`{what}.{field}`: a hook may only {verb} this field when an input of the template \
             does too"
        )),
        None => Ok(()),
    }
}

/// A boolean top-level field; absent or `null` is `false`.
pub(crate) fn flag(map: &Map<String, Value>, name: &str) -> Result<bool, String> {
    match map.get(name) {
        None | Some(Value::Null) => Ok(false),
        Some(Value::Bool(b)) => Ok(*b),
        Some(_) => Err(format!("`{name}` must be true or false")),
    }
}

/// One channel, or the reason it is skipped (with its key when that was valid).
fn check_channel(
    raw: &Value,
    config: &Config,
    rules: &InputRules<'_>,
    seen: &mut BTreeSet<String>,
) -> Result<Channel, (Option<String>, String)> {
    let Some(map) = raw.as_object() else {
        return Err((None, "is not an object".to_owned()));
    };
    let key = match map.get("key") {
        Some(Value::String(k)) if valid_key(k) => k.clone(),
        Some(Value::String(_)) => {
            return Err((
                None,
                "`key` must be letters, digits, '.', '_' and '-', starting with a letter or \
                 digit (at most 64 characters)"
                    .to_owned(),
            ));
        }
        _ => return Err((None, "`key` is missing or not a string".to_owned())),
    };
    if !seen.insert(key.clone()) {
        // The first channel with this key counts; its key stays "present".
        return Err((
            None,
            "its key appears more than once in the answer".to_owned(),
        ));
    }
    let fail = |reason: String| (Some(key.clone()), reason);
    let mut channel = descriptive(raw, &key).map_err(fail)?;
    channel.tags = tags(map).map_err(fail)?;
    channel.inputs = inputs(map, config, rules).map_err(fail)?;
    Ok(channel)
}

/// The descriptive fields of one entry (`name`, `category`, `logo`, `tvg_id`, `description`,
/// `service_name`, `provider`) as a [`Channel`] with `key`; `tags` and `inputs` are not read.
/// Shared with the answer of `stream.metadata`.
///
/// # Errors
///
/// Why the entry is skipped: not an object, a `${...}` reference anywhere in it, a field of
/// the wrong type, too long or with control characters, or a `logo` that is not an http(s) URL.
pub(crate) fn descriptive(raw: &Value, key: &str) -> Result<Channel, String> {
    let Some(map) = raw.as_object() else {
        return Err("is not an object".to_owned());
    };
    // No `${...}` anywhere: a provisioned input is parsed with the config model, whose secret
    // fields resolve `${env:NAME}` when used, so a reference would make gammity send one of
    // its own environment variables to a host the provider chose.
    if let Some(at) = reference_path(raw) {
        return Err(format!(
            "`{at}` contains a `${{...}}` reference; env and file references are not allowed in \
             a hook answer"
        ));
    }
    let channel = Channel {
        key: key.to_owned(),
        name: text(map, "name", MAX_TEXT_LEN)?,
        category: text(map, "category", MAX_TEXT_LEN)?,
        tvg_id: text(map, "tvg_id", MAX_TEXT_LEN)?,
        description: text(map, "description", MAX_DESCRIPTION_LEN)?,
        service_name: text(map, "service_name", MAX_TEXT_LEN)?,
        provider: text(map, "provider", MAX_TEXT_LEN)?,
        logo: text(map, "logo", MAX_LOGO_LEN)?,
        ..Channel::default()
    };
    if let Some(logo) = &channel.logo {
        let ok = reqwest::Url::parse(logo)
            .is_ok_and(|u| matches!(u.scheme(), "http" | "https") && u.host_str().is_some());
        if !ok {
            return Err("`logo` must be an http:// or https:// URL".to_owned());
        }
    }
    Ok(channel)
}

/// A text field: a string without control characters, trimmed; empty or `null` is not carried.
fn text(map: &Map<String, Value>, name: &str, max: usize) -> Result<Option<String>, String> {
    match map.get(name) {
        None | Some(Value::Null) => Ok(None),
        Some(Value::String(s)) => {
            let s = s.trim();
            if s.chars().count() > max {
                return Err(format!("`{name}` is longer than {max} characters"));
            }
            if s.chars().any(char::is_control) {
                return Err(format!("`{name}` contains control characters"));
            }
            Ok((!s.is_empty()).then(|| s.to_owned()))
        }
        Some(_) => Err(format!("`{name}` must be a string")),
    }
}

fn tags(map: &Map<String, Value>) -> Result<Option<Vec<String>>, String> {
    let list = match map.get("tags") {
        None | Some(Value::Null) => return Ok(None),
        Some(Value::Array(list)) => list,
        Some(_) => return Err("`tags` must be a list of strings".to_owned()),
    };
    if list.len() > MAX_TAGS {
        return Err(format!("`tags` has more than {MAX_TAGS} entries"));
    }
    let mut out: Vec<String> = Vec::new();
    for tag in list {
        let Some(tag) = tag.as_str().map(str::trim) else {
            return Err("`tags` must be a list of strings".to_owned());
        };
        if tag.is_empty() || tag.chars().count() > MAX_TAG_LEN || tag.chars().any(char::is_control)
        {
            return Err(format!(
                "a tag must be 1 to {MAX_TAG_LEN} characters without control characters"
            ));
        }
        if !out.iter().any(|t| t == tag) {
            out.push(tag.to_owned());
        }
    }
    Ok(Some(out))
}

fn inputs(
    map: &Map<String, Value>,
    config: &Config,
    rules: &InputRules<'_>,
) -> Result<Option<Vec<Input>>, String> {
    let list = match map.get("inputs") {
        None | Some(Value::Null) => return Ok(None),
        Some(Value::Array(list)) => list,
        Some(_) => return Err("`inputs` must be a list".to_owned()),
    };
    if list.is_empty() {
        return Err("`inputs` is empty".to_owned());
    }
    if list.len() > MAX_INPUTS {
        return Err(format!("more than {MAX_INPUTS} inputs"));
    }
    let mut out: Vec<Input> = Vec::new();
    for (i, raw) in list.iter().enumerate() {
        let what = format!("inputs[{i}]");
        let mut input: Input = serde_path_to_error::deserialize(raw).map_err(|e| {
            let path = e.path().to_string();
            let at = if path.is_empty() || path == "." || !safe_path(&path) {
                what.clone()
            } else {
                format!("{what}.{path}")
            };
            format!(
                "`{at}` is not a valid input: {}",
                error_kind(&e.into_inner().to_string())
            )
        })?;
        check_input(&input, config, rules.allowed_hosts, &what)?;
        check_sensitive(&input, rules.template, &what)?;
        // Every address of the input is checked again when it connects (redirects, HLS
        // playlists and segments, a name that points elsewhere later): what the answer said
        // about a guard does not count.
        input.set_guard(Some(InputGuard {
            allowed_hosts: rules.allowed_hosts.to_vec(),
        }));
        if !valid_input_id(input.id()) {
            return Err(format!(
                "`{what}.id` must be lower case letters, digits, '_' and '-', starting with a \
                 letter or digit (at most 64 characters)"
            ));
        }
        if out.iter().any(|o| o.id() == input.id()) {
            return Err(format!(
                "`{what}.id` is used by another input of the channel"
            ));
        }
        out.push(input);
    }
    Ok(Some(out))
}

fn valid_input_id(id: &str) -> bool {
    let mut chars = id.chars();
    matches!(chars.next(), Some(c) if c.is_ascii_lowercase() || c.is_ascii_digit())
        && id.len() <= 64
        && chars.all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || matches!(c, '_' | '-'))
}

/// The kind of a serde error without the value it may quote: `missing field `port``,
/// `invalid type`, `unknown field`, ... The names of missing fields come from the model, so
/// they stay; everything else from the answer is dropped.
fn error_kind(message: &str) -> String {
    if let Some(rest) = message.strip_prefix("missing field `")
        && let Some((field, _)) = rest.split_once('`')
        && safe_path(field)
    {
        return format!("missing field `{field}`");
    }
    for kind in [
        "invalid type",
        "invalid value",
        "invalid length",
        "unknown variant",
        "unknown field",
        "duplicate field",
    ] {
        if message.starts_with(kind) {
            return kind.to_owned();
        }
    }
    "invalid value".to_owned()
}

/// Whether a path (or a field name) is plain enough to show: letters, digits, `_`, `-`, `.`,
/// `[`, `]`, at most 128 characters.
fn safe_path(path: &str) -> bool {
    path.len() <= 128
        && path
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '_' | '-' | '.' | '[' | ']'))
}

/// The path of the first string or object key in `value` that contains `${` (keys that are
/// not plain show as `?`, so the reference itself is never echoed).
fn reference_path(value: &Value) -> Option<String> {
    fn walk(value: &Value, path: &mut Vec<String>) -> bool {
        match value {
            Value::String(s) => s.contains("${"),
            Value::Array(list) => list.iter().enumerate().any(|(i, v)| {
                path.push(format!("[{i}]"));
                let found = walk(v, path);
                if !found {
                    path.pop();
                }
                found
            }),
            Value::Object(map) => map.iter().any(|(k, v)| {
                let segment = if k.len() <= 64 && safe_path(k) && !k.contains(['[', ']']) {
                    k.clone()
                } else {
                    "?".to_owned()
                };
                path.push(format!(".{segment}"));
                let found = k.contains("${") || walk(v, path);
                if !found {
                    path.pop();
                }
                found
            }),
            _ => false,
        }
    }
    let mut path = Vec::new();
    walk(value, &mut path).then(|| {
        let joined = path.concat();
        joined.trim_start_matches('.').to_owned()
    })
}

/// The host names (never literal addresses) the inputs of `answer` name that `allowed_hosts`
/// does not list exactly: the names [`screen_names`] needs resolved. A name matched only by
/// a `*.suffix` pattern is resolved too: a pattern trusts names, not their addresses.
#[must_use]
pub(crate) fn names_to_resolve(answer: &Answer, allowed_hosts: &[String]) -> BTreeSet<String> {
    let patterns = HostPatterns::new(allowed_hosts);
    answer
        .channels
        .iter()
        .flat_map(|c| c.inputs.iter().flatten())
        .flat_map(input_hosts)
        .filter_map(|(_, host)| match HostOf::parse(&host) {
            HostOf::Name(name) if !patterns.lists_exactly(&HostOf::Name(name.clone())) => {
                Some(name)
            }
            _ => None,
        })
        .collect()
}

/// Why [`screen_names`] refuses a host name that `allowed_hosts` does not list exactly.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum NameRefusal {
    /// It resolved to a loopback, link-local, unspecified or multicast address.
    Internal,
    /// It did not resolve (or not in time).
    Unresolved,
}

impl NameRefusal {
    /// The reason for people.
    #[must_use]
    pub(crate) fn text(self) -> &'static str {
        match self {
            Self::Internal => "resolves to a local, link-local or multicast address",
            Self::Unresolved => "could not be resolved",
        }
    }
}

/// The verdict on a host name that `allowed_hosts` does not list exactly, from what it
/// resolved to (`None`: not looked up); `None` when the name may be used.
#[must_use]
pub(crate) fn name_refusal(resolved: Option<&Option<Vec<IpAddr>>>) -> Option<NameRefusal> {
    match resolved {
        Some(Some(ips)) if ips.iter().any(|ip| !AddressGuard::strict().allows(*ip)) => {
            Some(NameRefusal::Internal)
        }
        Some(Some(ips)) if !ips.is_empty() => None,
        _ => Some(NameRefusal::Unresolved),
    }
}

/// Skips the channels with an input whose host name `allowed_hosts` does not list exactly
/// (a `*.suffix` pattern does not count) and that
/// resolved to a loopback, link-local, unspecified or multicast address, or did not resolve
/// at all (`resolved` lacks it or holds `None`): the address policy of `input.resolve`,
/// applied when the answer is checked. The literal-address policy already ran in [`parse`].
pub(crate) fn screen_names(
    answer: &mut Answer,
    allowed_hosts: &[String],
    resolved: &BTreeMap<String, Option<Vec<IpAddr>>>,
) {
    let patterns = HostPatterns::new(allowed_hosts);
    let mut kept = Vec::with_capacity(answer.channels.len());
    for channel in std::mem::take(&mut answer.channels) {
        let refused = channel
            .inputs
            .iter()
            .flatten()
            .enumerate()
            .find_map(|(i, input)| {
                input_hosts(input).into_iter().find_map(|(field, host)| {
                    let HostOf::Name(name) = HostOf::parse(&host) else {
                        return None;
                    };
                    if patterns.lists_exactly(&HostOf::Name(name.clone())) {
                        return None;
                    }
                    let what = format!("inputs[{i}].{field}");
                    name_refusal(resolved.get(&name)).map(|why| match why {
                        NameRefusal::Internal => format!(
                            "the host of `{what}` resolves to a local, link-local or \
                             multicast address that allowed_hosts does not list"
                        ),
                        NameRefusal::Unresolved => {
                            format!("the host of `{what}` could not be resolved")
                        }
                    })
                })
            });
        match refused {
            None => kept.push(channel),
            Some(reason) => {
                answer.skipped.count += 1;
                answer
                    .skipped
                    .first_reason
                    .get_or_insert_with(|| format!("channel {:?}: {reason}", channel.key));
                answer.skipped.keys.insert(channel.key);
            }
        }
    }
    answer.channels = kept;
}

/// The hosts an input connects to, with the field that names each (`url`, `mirrors[0]`,
/// `host`). `udp` inputs name literal addresses only.
fn input_hosts(input: &Input) -> Vec<(String, String)> {
    let of_url = |field: String, raw: &str| {
        reqwest::Url::parse(raw)
            .ok()
            .and_then(|u| u.host_str().map(str::to_owned))
            .map(|h| (field, h))
    };
    let mut out = Vec::new();
    match input {
        Input::Http(i) => {
            out.extend(of_url("url".to_owned(), &i.url));
            for (k, m) in i.mirrors.iter().enumerate() {
                out.extend(of_url(format!("mirrors[{k}]"), m));
            }
        }
        Input::Hls(i) => {
            out.extend(of_url("url".to_owned(), &i.url));
            for (k, m) in i.mirrors.iter().enumerate() {
                out.extend(of_url(format!("mirrors[{k}]"), m));
            }
        }
        Input::Rtsp(i) => out.extend(of_url("url".to_owned(), &i.url)),
        Input::Rtmp(i) => {
            if let Some(url) = &i.url {
                out.extend(of_url("url".to_owned(), url));
            }
        }
        Input::Srt(i) => {
            if let Some(host) = i.host.as_deref().filter(|h| !h.is_empty()) {
                out.push(("host".to_owned(), host.to_owned()));
            }
        }
        _ => {}
    }
    out
}

/// Refuses an address with options after `#`: the config loader would turn them into fields
/// the check above never saw, and the stream would not load back as applied.
fn no_fragment(raw: &str, what: &str) -> Result<(), String> {
    if raw.contains('#') {
        return Err(format!(
            "`{what}` may not carry options after `#`; use the fields of the input"
        ));
    }
    Ok(())
}

/// The input types and caller modes a hook may create, and the host policy on every address.
fn check_input(
    input: &Input,
    config: &Config,
    allowed_hosts: &[String],
    what: &str,
) -> Result<(), String> {
    match input {
        Input::Udp(i) => check_udp_address(i.address, allowed_hosts, &format!("{what}.address"))?,
        Input::Http(i) => {
            no_fragment(&i.url, &format!("{what}.url"))?;
            check_input_url(
                &i.url,
                ResolveKind::Http,
                allowed_hosts,
                &format!("{what}.url"),
            )?;
            for (k, m) in i.mirrors.iter().enumerate() {
                no_fragment(m, &format!("{what}.mirrors[{k}]"))?;
                check_input_url(
                    m,
                    ResolveKind::Http,
                    allowed_hosts,
                    &format!("{what}.mirrors[{k}]"),
                )?;
            }
        }
        Input::Hls(i) => {
            no_fragment(&i.url, &format!("{what}.url"))?;
            check_input_url(
                &i.url,
                ResolveKind::Hls,
                allowed_hosts,
                &format!("{what}.url"),
            )?;
            for (k, m) in i.mirrors.iter().enumerate() {
                no_fragment(m, &format!("{what}.mirrors[{k}]"))?;
                check_input_url(
                    m,
                    ResolveKind::Hls,
                    allowed_hosts,
                    &format!("{what}.mirrors[{k}]"),
                )?;
            }
        }
        Input::Rtsp(i) => {
            no_fragment(&i.url, &format!("{what}.url"))?;
            check_input_url(
                &i.url,
                ResolveKind::Rtsp,
                allowed_hosts,
                &format!("{what}.url"),
            )?;
        }
        Input::Srt(i) => {
            if i.mode != SrtMode::Caller {
                return Err(format!(
                    "`{what}`: an srt input from a hook must be a caller"
                ));
            }
            // The paths of a bonded caller are addresses the checks here never see.
            if i.bonding.is_some() || !i.paths.is_empty() {
                return Err(format!(
                    "`{what}`: an srt input from a hook cannot be bonded (`bonding`, `paths`)"
                ));
            }
            let Some(host) = i.host.as_deref().filter(|h| !h.is_empty()) else {
                return Err(format!("`{what}.host` is required for an srt caller"));
            };
            let host = if host.contains(':') && !host.starts_with('[') {
                format!("[{host}]")
            } else {
                host.to_owned()
            };
            check_input_url(
                &format!("srt://{host}:{}", i.port),
                ResolveKind::Srt,
                allowed_hosts,
                &format!("{what}.host"),
            )?;
        }
        Input::Rtmp(i) => {
            if i.mode != RtmpMode::Caller {
                return Err(format!(
                    "`{what}`: an rtmp input from a hook must be a caller"
                ));
            }
            let Some(url) = i.url.as_deref() else {
                return Err(format!("`{what}.url` is required for an rtmp caller"));
            };
            no_fragment(url, &format!("{what}.url"))?;
            check_input_url(
                url,
                ResolveKind::Rtmp,
                allowed_hosts,
                &format!("{what}.url"),
            )?;
        }
        other => {
            return Err(format!(
                "`{what}`: an input of type {:?} cannot come from a hook (allowed: http, hls, \
                 udp, srt caller, rtsp, rtmp caller)",
                other.kind()
            ));
        }
    }
    if let Some(resolve) = input.resolve() {
        let ok = config
            .hooks
            .endpoints
            .iter()
            .any(|e| matches!(e, HookEndpoint::InputResolve(_)) && e.id() == resolve.hook);
        if !ok {
            return Err(format!(
                "`{what}.resolve.hook` is not an input_resolve endpoint of this config"
            ));
        }
    }
    Ok(())
}
