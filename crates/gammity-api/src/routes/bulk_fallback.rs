//! The `set_fallback` action of `POST /bulk/streams`: puts a picture or video of the media
//! library at the end of the inputs of every selected stream, or takes the fallback away.
//!
//! A stream's fallback is its last input when that is an `image` input (a slate) or a looping
//! `file` input that has another input in front of it. `set_fallback` replaces such an input
//! (keeping its id, priority, timeout and enabled flag) or appends a new one with the lowest
//! priority. A stream that is transcoded inline needs nothing special: the transcoder picks
//! the fallback up from the inputs (AD-75a). A stream without inputs gets the fallback as its
//! only input. A stream that is a rendition of a transcoder
//! (it has a `transcode` input) is left out: a fallback there would bypass the transcoder. The
//! web dashboard mirrors these rules in `ui/src/lib/bulkfallback.ts` for the review.

#![allow(
    clippy::result_large_err,
    reason = "errors are ready HTTP responses handed straight back to axum, once per request"
)]

use std::collections::HashSet;
use std::sync::Mutex;

use axum::http::StatusCode;
use axum::response::Response;
use gammity_config::MutationError;
use gammity_config::model::Input;
use serde_json::{Map, Value, json};

use crate::ApiState;
use crate::dto::{BulkFallback, BulkFallbackKind, BulkSkip, MediaKind};
use crate::media_library::Library;
use crate::router::fail;

fn push_skip(skipped: &Mutex<Vec<BulkSkip>>, id: &str, operation: usize, message: String) {
    skipped
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .push(BulkSkip {
            id: id.to_owned(),
            operation,
            message,
        });
}

/// A validated fallback: what to put, with the media id resolved to its path.
#[derive(Debug, Clone)]
pub(crate) enum Prepared {
    /// Remove the fallback.
    None,
    /// An `image` input.
    Picture { path: String, text: Option<String> },
    /// A looping `file` input.
    Video { path: String },
}

fn bad(code: &str, status: StatusCode, message: impl AsRef<str>) -> Response {
    fail(status, code, message.as_ref(), &[])
}

/// Checks the request and finds the file in the library.
pub(crate) async fn prepare(
    api: &ApiState,
    fallback: Option<&BulkFallback>,
) -> Result<Prepared, Response> {
    let Some(fallback) = fallback else {
        return Err(bad(
            "bad_request",
            StatusCode::BAD_REQUEST,
            "set_fallback needs a \"fallback\": {\"kind\": \"picture\" | \"video\" | \"none\", \"media\": id}",
        ));
    };
    if fallback.kind == BulkFallbackKind::None {
        if fallback.media.is_some() || fallback.text.is_some() {
            return Err(bad(
                "bad_request",
                StatusCode::BAD_REQUEST,
                "a fallback of kind none takes no media or text",
            ));
        }
        return Ok(Prepared::None);
    }
    let Some(id) = fallback.media.as_deref() else {
        return Err(bad(
            "bad_request",
            StatusCode::BAD_REQUEST,
            "the fallback needs a \"media\" id from the media library",
        ));
    };
    let config = api.config().config();
    let library = Library::of(&config, api.config().path());
    let Some(meta) = library.get(id).await else {
        return Err(bad(
            "media_not_found",
            StatusCode::NOT_FOUND,
            format!("there is no media file '{id}'"),
        ));
    };
    if meta.status != crate::dto::MediaStatus::Ready {
        return Err(bad(
            "media_not_ready",
            StatusCode::CONFLICT,
            format!("'{id}' is a variant that is not made yet (or failed)"),
        ));
    }
    let path = library.data_path(&meta).to_string_lossy().into_owned();
    match (fallback.kind, meta.kind) {
        (BulkFallbackKind::Picture, MediaKind::Picture) => Ok(Prepared::Picture {
            path,
            text: fallback
                .text
                .as_deref()
                .map(str::trim)
                .filter(|t| !t.is_empty())
                .map(str::to_owned),
        }),
        (BulkFallbackKind::Video, MediaKind::Video) => {
            if fallback.text.is_some() {
                return Err(bad(
                    "bad_request",
                    StatusCode::BAD_REQUEST,
                    "text goes on a picture fallback only",
                ));
            }
            Ok(Prepared::Video { path })
        }
        _ => Err(bad(
            "media_kind",
            StatusCode::UNPROCESSABLE_ENTITY,
            format!(
                "'{id}' is a {:?} but the fallback asks for a {:?}",
                meta.kind, fallback.kind
            )
            .to_lowercase(),
        )),
    }
}

/// The index of the fallback of a stream: its last input when that is a slate, or a looping
/// file with another input in front of it.
fn fallback_index(inputs: &[Input]) -> Option<usize> {
    let last = inputs.len().checked_sub(1)?;
    match &inputs[last] {
        Input::Image(_) => Some(last),
        Input::File(f) if f.looped && inputs.len() > 1 => Some(last),
        _ => None,
    }
}

fn unique_id(inputs: &[Input]) -> String {
    let taken: HashSet<&str> = inputs.iter().map(Input::id).collect();
    if !taken.contains("fallback") {
        return "fallback".to_owned();
    }
    (2..)
        .map(|n| format!("fallback-{n}"))
        .find(|id| !taken.contains(id.as_str()))
        .unwrap_or_else(|| "fallback-x".to_owned())
}

/// The input to put: `old` is the fallback it replaces, whose id, priority, timeout and
/// enabled flag carry over.
fn build(inputs: &[Input], old: Option<&Input>, what: &Prepared) -> Result<Input, MutationError> {
    let mut obj = Map::new();
    let old_value = old.and_then(|i| serde_json::to_value(i).ok());
    let old_field = |k: &str| old_value.as_ref().and_then(|v| v.get(k)).cloned();
    obj.insert(
        "id".to_owned(),
        old_field("id").unwrap_or_else(|| Value::String(unique_id(inputs))),
    );
    let (kind, path, text) = match what {
        Prepared::Picture { path, text } => ("image", path, text.as_deref()),
        Prepared::Video { path } => ("file", path, None),
        Prepared::None => unreachable!("none builds no input"),
    };
    obj.insert("type".to_owned(), json!(kind));
    obj.insert("path".to_owned(), json!(path));
    if let Some(text) = text {
        obj.insert("text".to_owned(), json!(text));
    }
    for key in ["enabled", "timeout_s"] {
        if let Some(v) = old_field(key) {
            obj.insert(key.to_owned(), v);
        }
    }
    match old_field("priority") {
        Some(p) => {
            obj.insert("priority".to_owned(), p);
        }
        None if old.is_none() => {
            // Appended after inputs with explicit priorities: stay the lowest.
            let explicit: Vec<u64> = inputs
                .iter()
                .filter_map(|i| serde_json::to_value(i).ok()?.get("priority")?.as_u64())
                .collect();
            if let Some(max) = explicit.iter().max() {
                let floor = u64::try_from(inputs.len()).unwrap_or(0);
                obj.insert("priority".to_owned(), json!((*max).max(floor) + 1));
            }
        }
        None => {}
    }
    serde_json::from_value(Value::Object(obj)).map_err(|e| {
        MutationError::rejected(
            422,
            "fallback_invalid",
            format!("the fallback input could not be built: {e}"),
        )
    })
}

/// Applies the fallback to `ids`; streams it does nothing for are put in `skipped`.
pub(crate) fn apply(
    config: &mut gammity_config::Draft,
    ids: &[String],
    what: &Prepared,
    skipped: &Mutex<Vec<BulkSkip>>,
) -> Result<(), MutationError> {
    let wanted: HashSet<&str> = ids.iter().map(String::as_str).collect();
    for stream in config
        .streams
        .iter_mut()
        .filter(|s| wanted.contains(s.id.as_str()))
    {
        let skip = |message: String| push_skip(skipped, &stream.id, 0, message);
        if let Some(Input::Transcode(t)) = stream
            .inputs
            .iter()
            .find(|i| matches!(i, Input::Transcode(t) if t.enabled))
        {
            skip(format!(
                "a rendition of transcoder '{}': put the fallback on its source stream",
                t.transcoder
            ));
            continue;
        }
        let index = fallback_index(&stream.inputs);
        if matches!(what, Prepared::None) {
            match index {
                Some(_) if stream.inputs.len() == 1 => {
                    skip("its only input is the picture, it cannot be removed".to_owned());
                }
                Some(i) => {
                    stream.inputs.remove(i);
                }
                None => skip("has no fallback".to_owned()),
            }
            continue;
        }
        // A stream without inputs gets the fallback as its only input.
        let new = build(&stream.inputs, index.map(|i| &stream.inputs[i]), what)?;
        match index {
            Some(i) => stream.inputs[i] = new,
            None => stream.inputs.push(new),
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use gammity_config::model::Config;

    fn draft(streams: &Value) -> gammity_config::Draft {
        let doc = json!({ "version": 1, "streams": streams });
        let config: Config = serde_json::from_value(doc.clone()).unwrap();
        gammity_config::Draft::new(config, doc)
    }

    fn picture() -> Prepared {
        Prepared::Picture {
            path: "/data/media/m0123456789ab.png".to_owned(),
            text: None,
        }
    }

    fn inputs_of(d: &gammity_config::Draft, id: &str) -> Value {
        let s = d.streams.iter().find(|s| s.id == id).unwrap();
        serde_json::to_value(&s.inputs).unwrap()
    }

    #[test]
    fn appends_replaces_and_removes() {
        let mut d = draft(&json!([
            { "id": "a", "inputs": [{ "type": "udp", "id": "main", "address": "239.1.1.1", "port": 5000 }] },
            { "id": "b", "inputs": [
                { "type": "udp", "id": "main", "address": "239.1.1.2", "port": 5000 },
                { "type": "image", "id": "slate", "path": "/old.png", "timeout_s": 9 }] },
            { "id": "c", "inputs": [{ "type": "udp", "id": "fallback", "address": "239.1.1.3", "port": 5000, "priority": 4 }] },
        ]));
        let ids: Vec<String> = ["a", "b", "c"].map(str::to_owned).to_vec();
        let skipped = Mutex::default();
        apply(&mut d, &ids, &picture(), &skipped).unwrap();
        // Appended, with the first free id.
        let a = inputs_of(&d, "a");
        assert_eq!(a[1]["id"], "fallback");
        assert_eq!(a[1]["path"], "/data/media/m0123456789ab.png");
        // Replaced: id and timeout stay.
        let b = inputs_of(&d, "b");
        assert_eq!(b.as_array().unwrap().len(), 2);
        assert_eq!(b[1]["id"], "slate");
        assert_eq!(b[1]["timeout_s"], 9);
        assert_eq!(b[1]["path"], "/data/media/m0123456789ab.png");
        // The id `fallback` was taken by a real input; the new one stays the lowest priority.
        let c = inputs_of(&d, "c");
        assert_eq!(c[1]["id"], "fallback-2");
        assert_eq!(c[1]["priority"], 5);

        // A video replaces a picture, and `none` removes it again.
        let video = Prepared::Video {
            path: "/data/media/m0123456789cd.ts".to_owned(),
        };
        apply(&mut d, &ids, &video, &skipped).unwrap();
        let b = inputs_of(&d, "b");
        assert_eq!(b[1]["type"], "file");
        assert_eq!(b[1]["id"], "slate");
        apply(&mut d, &ids, &Prepared::None, &skipped).unwrap();
        for id in ["a", "b", "c"] {
            assert_eq!(inputs_of(&d, id).as_array().unwrap().len(), 1, "{id}");
        }
        assert!(skipped.lock().unwrap().is_empty());
        // Nothing left to remove: reported for each stream.
        apply(&mut d, &ids, &Prepared::None, &skipped).unwrap();
        assert_eq!(skipped.lock().unwrap().len(), 3);
    }

    #[test]
    fn renditions_and_lone_slates_are_left_alone() {
        let mut d = draft(&json!([
            { "id": "r", "inputs": [{ "type": "transcode", "id": "t", "transcoder": "ladder", "rendition": "hd" }] },
            { "id": "s", "inputs": [{ "type": "image", "id": "only", "path": "/x.png" }] },
        ]));
        let ids: Vec<String> = ["r", "s"].map(str::to_owned).to_vec();
        let skipped = Mutex::default();
        apply(&mut d, &ids, &picture(), &skipped).unwrap();
        assert_eq!(inputs_of(&d, "r").as_array().unwrap().len(), 1);
        let skips = skipped.lock().unwrap().clone();
        assert_eq!(skips.len(), 1);
        assert_eq!(skips[0].id, "r");
        assert!(skips[0].message.contains("rendition"));
        apply(&mut d, &ids, &Prepared::None, &skipped).unwrap();
        assert_eq!(inputs_of(&d, "s").as_array().unwrap().len(), 1);
    }

    #[test]
    fn a_stream_without_inputs_gets_the_fallback_as_its_only_input() {
        let mut d = draft(&json!([{ "id": "e", "inputs": [] }]));
        let ids = vec!["e".to_owned()];
        let skipped = Mutex::default();
        apply(&mut d, &ids, &picture(), &skipped).unwrap();
        assert!(skipped.lock().unwrap().is_empty());
        assert_eq!(
            inputs_of(&d, "e"),
            json!([{ "type": "image", "id": "fallback", "path": "/data/media/m0123456789ab.png" }])
        );
        // The picture is all it has now: it cannot be removed, and a video replaces it.
        apply(&mut d, &ids, &Prepared::None, &skipped).unwrap();
        assert_eq!(skipped.lock().unwrap().len(), 1);
        let video = Prepared::Video {
            path: "/data/media/m0123456789cd.ts".to_owned(),
        };
        apply(&mut d, &ids, &video, &skipped).unwrap();
        let e = inputs_of(&d, "e");
        assert_eq!(e.as_array().unwrap().len(), 1);
        assert_eq!(e[0]["type"], "file");
        assert_eq!(e[0]["id"], "fallback");
    }
}
