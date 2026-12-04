//! The answer of a `source.discover` hook, parsed and checked (docs/hooks-source-discover.md).
//!
//! Pure: bytes and the config in, a checked channel list out. A channel that fails a check is
//! skipped and counted with the first reason; it never fails the run. Only a broken answer as
//! a whole (not JSON, too large, too many channels) is an error.

use std::collections::BTreeSet;

use gammity_config::model::{Config, DiscoverSource, HookEndpoint, Input, RtmpMode, SrtMode};
use gammity_core::ResolveKind;
use serde_json::{Map, Value};

use crate::hooks::resolve::{check_input_url, check_udp_address};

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
    let etag = match map.get("etag") {
        None | Some(Value::Null) => None,
        Some(Value::String(s)) if s.len() <= MAX_TEXT_LEN => Some(s.clone()),
        Some(_) => {
            return Err(format!(
                "`etag` must be a string of at most {MAX_TEXT_LEN} characters"
            ));
        }
    };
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
    let allowed_hosts = config
        .hooks
        .endpoints
        .iter()
        .find(|e| e.id() == source.hook)
        .map(HookEndpoint::allowed_hosts)
        .unwrap_or_default();
    let mut channels = Vec::new();
    let mut skipped = Skipped::default();
    let mut seen: BTreeSet<String> = BTreeSet::new();
    for (i, raw) in list.iter().enumerate() {
        match check_channel(raw, config, allowed_hosts, &mut seen) {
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

/// A boolean top-level field; absent or `null` is `false`.
fn flag(map: &Map<String, Value>, name: &str) -> Result<bool, String> {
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
    allowed_hosts: &[String],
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
    let mut channel = Channel {
        key: key.clone(),
        name: text(map, "name", MAX_TEXT_LEN).map_err(fail)?,
        category: text(map, "category", MAX_TEXT_LEN).map_err(fail)?,
        tvg_id: text(map, "tvg_id", MAX_TEXT_LEN).map_err(fail)?,
        description: text(map, "description", MAX_DESCRIPTION_LEN).map_err(fail)?,
        service_name: text(map, "service_name", MAX_TEXT_LEN).map_err(fail)?,
        provider: text(map, "provider", MAX_TEXT_LEN).map_err(fail)?,
        ..Channel::default()
    };
    channel.logo = text(map, "logo", MAX_LOGO_LEN).map_err(fail)?;
    if let Some(logo) = &channel.logo {
        let ok = reqwest::Url::parse(logo)
            .is_ok_and(|u| matches!(u.scheme(), "http" | "https") && u.host_str().is_some());
        if !ok {
            return Err(fail("`logo` must be an http:// or https:// URL".to_owned()));
        }
    }
    channel.tags = tags(map).map_err(fail)?;
    channel.inputs = inputs(map, config, allowed_hosts).map_err(fail)?;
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
    allowed_hosts: &[String],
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
        let input: Input = serde_json::from_value(raw.clone())
            .map_err(|e| format!("`{what}` is not a valid input: {e}"))?;
        check_input(&input, config, allowed_hosts, &what)?;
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
            check_input_url(
                &i.url,
                ResolveKind::Http,
                allowed_hosts,
                &format!("{what}.url"),
            )?;
            for (k, m) in i.mirrors.iter().enumerate() {
                check_input_url(
                    m,
                    ResolveKind::Http,
                    allowed_hosts,
                    &format!("{what}.mirrors[{k}]"),
                )?;
            }
        }
        Input::Hls(i) => {
            check_input_url(
                &i.url,
                ResolveKind::Hls,
                allowed_hosts,
                &format!("{what}.url"),
            )?;
            for (k, m) in i.mirrors.iter().enumerate() {
                check_input_url(
                    m,
                    ResolveKind::Hls,
                    allowed_hosts,
                    &format!("{what}.mirrors[{k}]"),
                )?;
            }
        }
        Input::Rtsp(i) => {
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
