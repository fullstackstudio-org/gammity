//! The fallback in force for a stream: its own, the per-stream `backup.fallback`, the global
//! `settings.failover.fallback`, or none.
//!
//! The runtime appends the fallback in force as the last input of the stream (the lowest
//! priority, see [`resolve`]); the config keeps it in one place. The rules:
//!
//! 1. A stream whose last input is a fallback of its own ([`own_fallback`]: an `image` input,
//!    or a looping `file` input behind another input) keeps it; nothing is appended.
//! 2. A stream that is a rendition of a transcoder (an enabled `transcode` or internal
//!    fallback input) gets nothing: a fallback there would bypass the transcoder. Its source
//!    stream gets one (and the transcoder encodes it).
//! 3. Otherwise `streams[].backup.fallback` when set (`"none"` opts out), else
//!    `settings.failover.fallback`.
//! 4. The global fallback is skipped for a stream that the fallback stream reads, directly or
//!    through other `stream` inputs and fallbacks, and for that stream itself: it would loop.
//!
//! Pure functions; the validation reports what a config makes impossible (a per-stream
//! fallback that loops, an unknown stream).

use std::collections::{BTreeSet, HashMap};

use serde::Serialize;
use serde_json::json;

use crate::model::{Config, Fallback, Input, Stream};

/// The id of the appended fallback input (`fallback-2`, ... when the stream has an input with
/// that id already).
pub const INPUT_ID: &str = "fallback";

/// Where the fallback of a stream comes from.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Origin {
    /// The stream's own last input (an `image` input or a looping `file` input).
    Own,
    /// `streams[].backup.fallback`.
    Stream,
    /// `settings.failover.fallback`.
    Global,
    /// No fallback.
    None,
}

/// The fallback in force for one stream.
#[derive(Debug, Clone, PartialEq)]
pub struct Resolved {
    /// Where it comes from.
    pub origin: Origin,
    /// The fallback (for [`Origin::Stream`] and [`Origin::Global`]).
    pub fallback: Option<Fallback>,
    /// The id of the input that is the fallback: the stream's own input, or the appended one.
    pub input_id: Option<String>,
    /// The input the runtime appends (for [`Origin::Stream`] and [`Origin::Global`]).
    pub input: Option<Input>,
    /// Why a fallback that is configured does not apply, for people.
    pub skipped: Option<String>,
}

impl Resolved {
    fn none(skipped: Option<String>) -> Self {
        Self {
            origin: Origin::None,
            fallback: None,
            input_id: None,
            input: None,
            skipped,
        }
    }
}

/// The stream's own fallback input: its last input when that is an `image` input, or a
/// looping `file` input with another input in front of it (the rule of the media library and
/// the bulk editor).
#[must_use]
pub fn own_fallback(stream: &Stream) -> Option<&Input> {
    let last = stream.inputs.last()?;
    match last {
        Input::Image(_) => Some(last),
        Input::File(f) if f.looped && stream.inputs.len() >= 2 => Some(last),
        _ => None,
    }
}

/// Whether `stream` is a rendition stream of a transcoder (an enabled `transcode` input or an
/// internal fallback input): it never gets a fallback appended.
#[must_use]
pub fn is_rendition(stream: &Stream) -> bool {
    stream
        .inputs
        .iter()
        .any(|i| i.enabled() && matches!(i, Input::Transcode(_) | Input::Fallback(_)))
}

/// The stream ids `stream` reads with an enabled `stream` input.
fn input_targets(stream: &Stream) -> impl Iterator<Item = &str> {
    stream.inputs.iter().filter_map(|i| match i {
        Input::Stream(s) if s.enabled => Some(s.stream.as_str()),
        _ => None,
    })
}

/// The stream `stream`'s own `backup.fallback` reads, when it applies (no own fallback input,
/// not a rendition).
fn override_target(stream: &Stream) -> Option<&str> {
    match &stream.backup.fallback {
        Some(Fallback::Stream(t)) if own_fallback(stream).is_none() && !is_rendition(stream) => {
            Some(t.as_str())
        }
        _ => None,
    }
}

/// Every stream `from` reads, directly or indirectly, through enabled `stream` inputs and
/// per-stream `stream` fallbacks (not through the global fallback), `from` included.
#[must_use]
pub fn reads(config: &Config, from: &str) -> BTreeSet<String> {
    let by_id: HashMap<&str, &Stream> = config
        .streams
        .iter()
        .filter(|s| s.enabled)
        .map(|s| (s.id.as_str(), s))
        .collect();
    let mut seen = BTreeSet::new();
    let mut todo = vec![from.to_owned()];
    while let Some(id) = todo.pop() {
        if !seen.insert(id.clone()) {
            continue;
        }
        if let Some(s) = by_id.get(id.as_str()) {
            todo.extend(input_targets(s).map(str::to_owned));
            todo.extend(override_target(s).map(str::to_owned));
        }
    }
    seen
}

/// The fallback in force for `stream` of `config` (see the module docs).
#[must_use]
pub fn resolve(config: &Config, stream: &Stream) -> Resolved {
    if let Some(own) = own_fallback(stream) {
        return Resolved {
            origin: Origin::Own,
            fallback: None,
            input_id: Some(own.id().to_owned()),
            input: None,
            skipped: None,
        };
    }
    let (origin, fallback) = match (&stream.backup.fallback, &config.settings.failover.fallback) {
        (Some(Fallback::None), _) | (None, None | Some(Fallback::None)) => {
            return Resolved::none(None);
        }
        (Some(f), _) => (Origin::Stream, f),
        (None, Some(f)) => (Origin::Global, f),
    };
    if stream.inputs.is_empty() {
        return Resolved::none(Some("the stream has no inputs".to_owned()));
    }
    if is_rendition(stream) {
        return Resolved::none(Some(
            "the stream is a rendition of a transcoder: its source stream has the fallback"
                .to_owned(),
        ));
    }
    if let Fallback::Stream(target) = fallback {
        if target == &stream.id {
            return Resolved::none(Some("it is the fallback stream itself".to_owned()));
        }
        if origin == Origin::Global && reads(config, target).contains(&stream.id) {
            return Resolved::none(Some(format!(
                "the fallback stream {target:?} reads this stream: it would loop"
            )));
        }
    }
    let id = free_id(stream);
    let priority = stream
        .inputs
        .iter()
        .enumerate()
        .map(|(n, i)| {
            i.priority()
                .unwrap_or_else(|| u32::try_from(n + 1).unwrap_or(u32::MAX))
        })
        .max()
        .unwrap_or(0)
        .saturating_add(1);
    let input = input_for(fallback, &id, priority);
    Resolved {
        origin,
        fallback: Some(fallback.clone()),
        input_id: input.as_ref().map(|_| id),
        input,
        skipped: None,
    }
}

/// `stream` with the fallback in force appended as its last input, when one is appended; the
/// stream itself otherwise.
#[must_use]
pub fn with_fallback(config: &Config, stream: &Stream) -> Option<Stream> {
    let input = resolve(config, stream).input?;
    let mut s = stream.clone();
    s.inputs.push(input);
    Some(s)
}

/// The input that is appended for `fallback`, with id `id` and failover priority `priority`
/// (lower than every other input). `None` for [`Fallback::None`].
#[must_use]
pub fn input_for(fallback: &Fallback, id: &str, priority: u32) -> Option<Input> {
    let value = match fallback {
        Fallback::None => return None,
        Fallback::Image(i) => {
            let mut v = json!({ "type": "image", "id": id, "priority": priority });
            if let Some(path) = &i.path {
                v["path"] = json!(path);
            }
            if let Some(url) = &i.url {
                v["url"] = json!(url);
            }
            if let Some(text) = &i.text {
                v["text"] = json!(text);
            }
            v
        }
        Fallback::File(f) => json!({
            "type": "file", "id": id, "priority": priority, "path": f.path, "loop": f.looped
        }),
        Fallback::Stream(t) => json!({
            "type": "stream", "id": id, "priority": priority, "stream": t
        }),
        Fallback::Gammity(g) => {
            let mut v = json!({
                "type": "gammity", "id": id, "priority": priority,
                "from": g.from, "stream": g.stream, "transport": g.transport,
            });
            if let Some(stage) = &g.stage {
                v["stage"] = json!(stage);
            }
            if let Some(latency) = g.latency_ms {
                v["latency_ms"] = json!(latency);
            }
            v
        }
    };
    serde_json::from_value(value).ok()
}

/// `fallback`, or `fallback-2`, `fallback-3`, ... : the first id no input of `stream` has.
fn free_id(stream: &Stream) -> String {
    let taken = |id: &str| stream.inputs.iter().any(|i| i.id() == id);
    if !taken(INPUT_ID) {
        return INPUT_ID.to_owned();
    }
    (2..)
        .map(|n| format!("{INPUT_ID}-{n}"))
        .find(|id| !taken(id))
        .unwrap_or_else(|| INPUT_ID.to_owned())
}

/// The enabled streams whose appended fallback differs between `old` and `new` (both
/// enabled in both): they restart with the new input. Streams that appear or go are not
/// listed.
#[must_use]
pub fn changed(old: &Config, new: &Config) -> Vec<String> {
    new.streams
        .iter()
        .filter(|n| n.enabled)
        .filter_map(|n| {
            let o = old.streams.iter().find(|o| o.enabled && o.id == n.id)?;
            (resolve(old, o).input != resolve(new, n).input).then(|| n.id.clone())
        })
        .collect()
}

#[cfg(test)]
#[allow(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::needless_pass_by_value
)]
mod tests {
    use super::*;

    fn config(v: serde_json::Value) -> Config {
        let mut base = json!({ "version": 1 });
        for (k, val) in v.as_object().unwrap() {
            base[k] = val.clone();
        }
        serde_json::from_value(base).unwrap()
    }

    fn udp(id: &str, port: u16) -> serde_json::Value {
        json!({ "type": "udp", "id": id, "address": "127.0.0.1", "port": port })
    }

    #[test]
    fn the_global_fallback_is_appended_with_the_lowest_priority() {
        let c = config(json!({
            "settings": { "failover": { "fallback": { "image": { "path": "/srv/slate.png", "text": "No signal" } } } },
            "streams": [
                { "id": "a", "inputs": [udp("main", 5000), json!({ "type": "udp", "id": "backup", "address": "127.0.0.1", "port": 5001, "priority": 7 })] }
            ]
        }));
        let r = resolve(&c, &c.streams[0]);
        assert_eq!(r.origin, Origin::Global);
        assert_eq!(r.input_id.as_deref(), Some("fallback"));
        let input = r.input.unwrap();
        assert_eq!(input.kind(), "image");
        assert_eq!(
            input.priority(),
            Some(8),
            "after the highest priority number"
        );
        let Input::Image(img) = input else {
            unreachable!()
        };
        assert_eq!(img.text.as_deref(), Some("No signal"));
    }

    #[test]
    fn an_own_fallback_wins_and_none_opts_out() {
        let c = config(json!({
            "settings": { "failover": { "fallback": { "stream": "slate" } } },
            "streams": [
                { "id": "slate", "inputs": [udp("main", 5000)] },
                { "id": "own", "inputs": [udp("main", 5001), { "type": "image", "id": "pic", "path": "/x.png" }] },
                { "id": "out", "inputs": [udp("main", 5002)], "backup": { "fallback": "none" } },
                { "id": "mine", "inputs": [udp("main", 5003), { "type": "udp", "id": "fallback", "address": "127.0.0.1", "port": 5004 }],
                  "backup": { "fallback": { "file": { "path": "/clip.ts" } } } },
                { "id": "plain", "inputs": [udp("main", 5005)] }
            ]
        }));
        let r = |id: &str| resolve(&c, c.stream(id).unwrap());
        assert_eq!(r("own").origin, Origin::Own);
        assert_eq!(r("own").input_id.as_deref(), Some("pic"));
        assert_eq!(r("out").origin, Origin::None);
        assert_eq!(r("mine").origin, Origin::Stream);
        assert_eq!(r("mine").input_id.as_deref(), Some("fallback-2"));
        assert_eq!(r("plain").origin, Origin::Global);
        assert_eq!(r("plain").input.unwrap().kind(), "stream");
        // The fallback stream does not get itself.
        assert_eq!(r("slate").origin, Origin::None);
        assert!(r("slate").skipped.is_some());
    }

    #[test]
    fn the_global_fallback_skips_the_streams_the_fallback_stream_reads() {
        let c = config(json!({
            "settings": { "failover": { "fallback": { "stream": "slate" } } },
            "streams": [
                { "id": "slate", "inputs": [{ "type": "stream", "id": "s", "stream": "mid" }] },
                { "id": "mid", "inputs": [{ "type": "stream", "id": "s", "stream": "base" }] },
                { "id": "base", "inputs": [udp("main", 5000)] },
                { "id": "other", "inputs": [udp("main", 5001)] }
            ]
        }));
        let r = |id: &str| resolve(&c, c.stream(id).unwrap()).origin;
        assert_eq!(r("slate"), Origin::None);
        assert_eq!(r("mid"), Origin::None);
        assert_eq!(r("base"), Origin::None);
        assert_eq!(r("other"), Origin::Global);
    }

    #[test]
    fn renditions_get_no_fallback() {
        let c = config(json!({
            "settings": { "failover": { "fallback": { "image": { "url": "https://example.com/s.png" } } } },
            "streams": [
                { "id": "r", "inputs": [{ "type": "transcode", "id": "t", "transcoder": "tc", "rendition": "hd" }] }
            ]
        }));
        assert_eq!(resolve(&c, &c.streams[0]).origin, Origin::None);
    }

    #[test]
    fn a_change_of_the_global_fallback_touches_only_the_streams_it_applies_to() {
        let streams = json!([
            { "id": "a", "inputs": [udp("main", 5000)] },
            { "id": "own", "inputs": [udp("main", 5001), { "type": "image", "id": "pic", "path": "/x.png" }] },
            { "id": "out", "inputs": [udp("main", 5002)], "backup": { "fallback": "none" } }
        ]);
        let old = config(json!({ "streams": streams }));
        let new = config(json!({
            "settings": { "failover": { "fallback": { "file": { "path": "/clip.ts" } } } },
            "streams": streams
        }));
        assert_eq!(changed(&old, &new), vec!["a".to_owned()]);
        assert!(changed(&new, &new).is_empty());
    }
}
