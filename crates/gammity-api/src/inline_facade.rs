//! The API facade of inline stream transcoding (AD-75, package 13.13b.3): one resolver over the
//! [`InlineMap`] of the effective config, used by every route instead of string handling.
//!
//! A stream with `transcode` is lowered into parts with internal ids (`tv~source`, `tv~sd`,
//! transcoder `tv~transcode`; the primary rendition keeps the stream's own id). The operator
//! sees one stream `tv`. This module answers, for one consistent [`Effective`]:
//!
//! - [`Facade::facet`]: which part serves a facet of the stream (its inputs, SCTE-35
//!   insertion, capture and ECM are those of the source part; outputs and preview those of
//!   the primary rendition; the archive that of whichever part records);
//! - [`Facade::owner`]: the parent stream and the part of an internal id;
//! - [`Facade::part`]: the internal id of `?part=source|<rendition id>`;
//! - [`Facade::managed_conflict`]: the `409 managed_by_stream` of a write to a part;
//! - [`Facade::display`]: a text that names parts in the words of the operator.
//!
//! The facade holds the `Arc<Effective>` it was made from, so a route that reads the config
//! and the map through it never sees a torn view across a reload.

use std::sync::Arc;

use axum::http::StatusCode;
use axum::response::Response;
use gammity_config::effective::Effective;
use gammity_config::inline::{INPUT_ID, InlineMap, InlineStream, Role, SOURCE, TRANSCODE};
use gammity_config::model::Config;

use crate::ApiState;
use crate::router::fail;

/// A facet of a stream that one part of an inline stream serves.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Facet {
    /// The inputs, failover and manual input selection: the source part.
    Inputs,
    /// The outgoing stream (outputs, analyzer of what viewers get): the primary rendition.
    Output,
    /// The DVR recorder: the part that records (`transcode.record`).
    Dvr,
    /// Manual SCTE-35 insertion: the source part, so every rendition carries the cue.
    Scte35,
    /// Packet capture: the source part for `side=input`, else the primary rendition.
    Capture,
    /// Descrambling (ECM): the source part.
    Ecm,
    /// The preview picture: the primary rendition.
    Preview,
}

/// A part of an inline stream, as the operator names it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum PartRef<'a> {
    /// The stream before the transcoder.
    Source,
    /// A rendition; the primary one is the stream itself.
    Rendition {
        /// Rendition id.
        id: &'a str,
        /// Whether it is the first (primary) rendition.
        primary: bool,
    },
    /// The transcoder.
    Transcoder,
}

impl PartRef<'_> {
    /// The name of the part: `source`, the rendition id, or `transcode`.
    pub(crate) fn name(&self) -> &str {
        match self {
            Self::Source => SOURCE,
            Self::Rendition { id, .. } => id,
            Self::Transcoder => TRANSCODE,
        }
    }

    /// The role of the part in the API: `source`, `rendition` or `transcoder`.
    pub(crate) fn role(&self) -> &'static str {
        match self {
            Self::Source => "source",
            Self::Rendition { .. } => "rendition",
            Self::Transcoder => "transcoder",
        }
    }
}

/// An event as told to the operator: see [`Facade::event_scope`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct EventScope {
    /// The parent stream.
    pub(crate) stream: String,
    /// `source`, a rendition id or `transcode`.
    pub(crate) part: String,
    /// The event's `input` was the (internal) id of the transcoder: it is dropped, the part
    /// says it.
    pub(crate) drop_input: bool,
    /// The event is about the generated `transcode` input of a rendition (it switched to it
    /// when the stream started, or the transcoder stopped delivering): nobody configured that
    /// input, and the transcoder's own events and the state of the stream say what happened,
    /// so the event is not told at all.
    pub(crate) internal: bool,
}

/// Why `?part=` names nothing.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum PartError {
    /// The stream is not transcoded inline, so it has no parts.
    NotInline,
    /// The stream has no part with that name.
    Unknown,
}

/// The resolver over one effective config (see the module docs).
#[derive(Debug, Clone)]
pub(crate) struct Facade {
    effective: Arc<Effective>,
}

impl Facade {
    /// The facade of the running effective config.
    pub(crate) fn of(api: &ApiState) -> Self {
        Self::new(api.config().effective_state())
    }

    /// The facade of `effective`.
    pub(crate) fn new(effective: Arc<Effective>) -> Self {
        Self { effective }
    }

    /// The effective config the facade reads.
    pub(crate) fn config(&self) -> &Config {
        &self.effective.config
    }

    /// The inline map of the same effective config.
    pub(crate) fn map(&self) -> &InlineMap {
        &self.effective.inline
    }

    /// The inline stream `parent`, when it is transcoded inline.
    pub(crate) fn inline(&self, parent: &str) -> Option<&InlineStream> {
        self.map().stream(parent)
    }

    /// Whether `id` is a part that is never shown as a stream of its own (the source, a
    /// rendition other than the primary one, or a transcoder).
    pub(crate) fn is_hidden(&self, id: &str) -> bool {
        self.map().is_hidden(id)
    }

    /// The parent stream and the part of lowered stream or transcoder `id`. The primary
    /// rendition is a part of the stream with its own id.
    pub(crate) fn owner(&self, id: &str) -> Option<(&str, PartRef<'_>)> {
        let map = self.map();
        let parent = map.parent_of(id)?;
        let part = match map.role(id)? {
            Role::Source => PartRef::Source,
            Role::Transcoder => PartRef::Transcoder,
            Role::Rendition { rendition, primary } => PartRef::Rendition {
                id: rendition,
                primary,
            },
        };
        Some((parent, part))
    }

    /// The parent of a hidden part, else `id` itself.
    pub(crate) fn parent_or_self<'a>(&'a self, id: &'a str) -> &'a str {
        self.owner(id).map_or(id, |(p, _)| p)
    }

    /// The parent stream and part name of internal id `id` as events carry them: the stream
    /// the operator knows, and `source`, a rendition id or `transcode` (`None` for a stream
    /// that is not transcoded inline). The primary rendition is a part named after its
    /// rendition id.
    pub(crate) fn scope(&self, id: &str) -> Option<(String, String)> {
        let (parent, part) = self.owner(id)?;
        Some((parent.to_owned(), part.name().to_owned()))
    }

    /// How an event of lowered stream `stream` (with `input`, which for the events of a
    /// transcoder is the transcoder's id) is told to the operator: of the parent stream, with
    /// the part it is about. `None` when nothing is to change (the stream is not part of an
    /// inline stream and `input` is not an inline transcoder).
    pub(crate) fn event_scope(&self, stream: &str, input: Option<&str>) -> Option<EventScope> {
        if self.map().is_empty() {
            return None;
        }
        if let Some((parent, PartRef::Transcoder)) = input.and_then(|i| self.owner(i)) {
            return Some(EventScope {
                stream: parent.to_owned(),
                part: TRANSCODE.to_owned(),
                drop_input: true,
                internal: false,
            });
        }
        let (parent, part) = self.owner(stream)?;
        let internal = matches!(part, PartRef::Rendition { .. }) && input == Some(INPUT_ID);
        Some(EventScope {
            stream: parent.to_owned(),
            part: part.name().to_owned(),
            drop_input: false,
            internal,
        })
    }

    /// Like [`Facade::scope`] for a client session: only a session on a hidden part (the
    /// source part or a rendition other than the primary one) is attributed to its parent
    /// with the part; a session on the stream itself has no part.
    pub(crate) fn session_scope(&self, id: &str) -> Option<(String, String)> {
        if self.is_hidden(id) {
            self.scope(id)
        } else {
            None
        }
    }

    /// The internal id that serves `facet` of stream `id`; `id` itself for a stream that is
    /// not transcoded inline (or for an internal id).
    pub(crate) fn facet(&self, id: &str, facet: Facet) -> String {
        let Some(s) = self.inline(id) else {
            return id.to_owned();
        };
        match facet {
            Facet::Inputs | Facet::Scte35 | Facet::Ecm | Facet::Capture => s.source.clone(),
            Facet::Output | Facet::Preview => id.to_owned(),
            Facet::Dvr => s
                .parts()
                .into_iter()
                .find(|p| self.config().stream(p).is_some_and(|c| c.dvr.is_some()))
                .unwrap_or(id)
                .to_owned(),
        }
    }

    /// The internal id of part `name` (`source` or a rendition id) of stream `parent`.
    pub(crate) fn part(&self, parent: &str, name: &str) -> Result<String, PartError> {
        let s = self.inline(parent).ok_or(PartError::NotInline)?;
        if name == SOURCE {
            return Ok(s.source.clone());
        }
        s.renditions
            .iter()
            .find(|r| r.id == name)
            .map(|r| r.stream.clone())
            .ok_or(PartError::Unknown)
    }

    /// The id a route reads for stream `id` with an optional `?part=`: the part's internal id,
    /// else the internal id of `facet`. The error is the ready response.
    pub(crate) fn resolve(
        &self,
        id: &str,
        part: Option<&str>,
        facet: Facet,
    ) -> Result<String, Box<Response>> {
        match part.filter(|p| !p.is_empty()) {
            None => Ok(self.facet(id, facet)),
            Some(name) => self
                .part(id, name)
                .map_err(|e| Box::new(part_error(id, name, &e))),
        }
    }

    /// `409 managed_by_stream` for a write to a part of a stream that is transcoded inline:
    /// the part is generated from its parent, which is where changes go.
    pub(crate) fn managed_conflict(&self, id: &str) -> Option<Response> {
        let (parent, part) = self.owner(id)?;
        if !self.is_hidden(id) {
            return None;
        }
        Some(fail(
            StatusCode::CONFLICT,
            "managed_by_stream",
            &format!(
                "'{id}' is the {} of stream '{parent}', which is transcoded inline: change \
                 stream '{parent}' instead",
                describe(part)
            ),
            &[],
        ))
    }

    /// `text` with every internal id in it named as the operator knows it: the source part
    /// is the stream itself (`stream tv~source, input a` -> `stream tv, input a`), another
    /// rendition is `tv (rendition sd)`, the transcoder `tv (transcoder)`.
    pub(crate) fn display(&self, text: &str) -> String {
        if self.map().is_empty() || !text.contains(gammity_config::inline::SEPARATOR) {
            return text.to_owned();
        }
        let is_id = |c: char| c.is_ascii_alphanumeric() || matches!(c, '_' | '-' | '~');
        let mut out = String::with_capacity(text.len());
        let mut rest = text;
        while let Some(start) = rest.find(is_id) {
            out.push_str(&rest[..start]);
            let token_len = rest[start..]
                .find(|c| !is_id(c))
                .unwrap_or(rest.len() - start);
            let token = &rest[start..start + token_len];
            match self.owner(token).filter(|_| self.is_hidden(token)) {
                Some((parent, PartRef::Source)) => out.push_str(parent),
                Some((parent, part)) => {
                    out.push_str(&format!("{parent} ({})", describe(part)));
                }
                None => out.push_str(token),
            }
            rest = &rest[start + token_len..];
        }
        out.push_str(rest);
        out
    }
}

/// `source`, `rendition sd`, `transcoder`.
fn describe(part: PartRef<'_>) -> String {
    match part {
        PartRef::Source => "source part".to_owned(),
        PartRef::Rendition { id, .. } => format!("rendition {id}"),
        PartRef::Transcoder => "transcoder".to_owned(),
    }
}

/// The response of a `?part=` that names nothing.
pub(crate) fn part_error(id: &str, name: &str, e: &PartError) -> Response {
    match e {
        PartError::NotInline => fail(
            StatusCode::BAD_REQUEST,
            "not_transcoded",
            &format!("stream '{id}' is not transcoded inline, so it has no part '{name}'"),
            &[],
        ),
        PartError::Unknown => fail(
            StatusCode::NOT_FOUND,
            "part_not_found",
            &format!(
                "stream '{id}' has no part '{name}' (use `source` or one of its rendition ids)"
            ),
            &[],
        ),
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use super::*;

    fn facade(json: &str) -> Facade {
        let config: Config = serde_json::from_str(json).unwrap();
        Facade::new(Arc::new(Effective::of_file(Arc::new(config))))
    }

    fn inline_config(record: &str) -> Facade {
        facade(&format!(
            r#"{{ "version": 1, "streams": [
                {{ "id": "tv", "inputs": [{{ "type": "udp", "id": "a", "address": "239.255.0.1", "port": 1234 }}],
                   "dvr": {{ "enabled": true }},
                   "transcode": {{ "record": "{record}", "renditions": [
                       {{ "id": "hd", "video": {{ "codec": "h264", "height": 720, "bitrate_kbps": 2000 }} }},
                       {{ "id": "sd", "video": {{ "codec": "h264", "height": 360, "bitrate_kbps": 800 }} }} ] }},
                   "outputs": [{{ "type": "hls", "id": "hls" }}] }},
                {{ "id": "plain", "inputs": [{{ "type": "udp", "id": "a", "address": "239.255.0.2", "port": 1234 }}] }}
            ] }}"#
        ))
    }

    #[test]
    fn facets_route_to_the_right_part() {
        let f = inline_config("output");
        assert_eq!(f.facet("tv", Facet::Inputs), "tv~source");
        assert_eq!(f.facet("tv", Facet::Scte35), "tv~source");
        assert_eq!(f.facet("tv", Facet::Ecm), "tv~source");
        assert_eq!(f.facet("tv", Facet::Output), "tv");
        assert_eq!(f.facet("tv", Facet::Preview), "tv");
        assert_eq!(f.facet("tv", Facet::Dvr), "tv");
        assert_eq!(f.facet("plain", Facet::Inputs), "plain");
        assert_eq!(f.facet("tv~sd", Facet::Inputs), "tv~sd");
        let f = inline_config("source");
        assert_eq!(f.facet("tv", Facet::Dvr), "tv~source");
    }

    #[test]
    fn owners_parts_and_conflicts() {
        let f = inline_config("output");
        assert_eq!(
            f.owner("tv~sd"),
            Some((
                "tv",
                PartRef::Rendition {
                    id: "sd",
                    primary: false
                }
            ))
        );
        assert_eq!(
            f.owner("tv"),
            Some((
                "tv",
                PartRef::Rendition {
                    id: "hd",
                    primary: true
                }
            ))
        );
        assert_eq!(f.owner("tv~transcode"), Some(("tv", PartRef::Transcoder)));
        assert_eq!(f.owner("plain"), None);
        assert_eq!(f.part("tv", "source").unwrap(), "tv~source");
        assert_eq!(f.part("tv", "hd").unwrap(), "tv");
        assert_eq!(f.part("tv", "sd").unwrap(), "tv~sd");
        assert_eq!(f.part("tv", "xx"), Err(PartError::Unknown));
        assert_eq!(f.part("plain", "source"), Err(PartError::NotInline));
        assert!(f.managed_conflict("tv~sd").is_some());
        assert!(f.managed_conflict("tv~source").is_some());
        assert!(f.managed_conflict("tv").is_none());
        assert!(f.managed_conflict("plain").is_none());
        assert_eq!(f.parent_or_self("tv~source"), "tv");
        assert_eq!(f.parent_or_self("plain"), "plain");
    }

    #[test]
    fn events_and_sessions_are_told_of_the_parent() {
        let f = inline_config("output");
        let scope = |stream: &str, input: Option<&str>| f.event_scope(stream, input);
        let of = |stream: &str, part: &str, drop_input: bool| {
            Some(EventScope {
                stream: stream.to_owned(),
                part: part.to_owned(),
                drop_input,
                internal: false,
            })
        };
        assert_eq!(scope("tv~source", Some("a")), of("tv", "source", false));
        assert_eq!(scope("tv~sd", None), of("tv", "sd", false));
        // The primary rendition is the stream itself, a part named after its rendition.
        assert_eq!(scope("tv", None), of("tv", "hd", false));
        // The events of a transcoder name it in `input`.
        assert_eq!(
            scope("tv~source", Some("tv~transcode")),
            of("tv", "transcode", true)
        );
        // An event about the generated input of a rendition is not told.
        assert!(scope("tv", Some("transcode")).unwrap().internal);
        assert!(scope("tv~sd", Some("transcode")).unwrap().internal);
        assert!(!scope("tv~source", Some("transcode")).unwrap().internal);
        // Other streams, and standalone transcoders, are left alone.
        assert_eq!(scope("plain", None), None);
        assert_eq!(scope("plain", Some("ladder")), None);
        assert_eq!(scope("", None), None);

        // Only a session on a hidden part is attributed to its parent.
        assert_eq!(
            f.session_scope("tv~sd"),
            Some(("tv".to_owned(), "sd".to_owned()))
        );
        assert_eq!(
            f.session_scope("tv~source"),
            Some(("tv".to_owned(), "source".to_owned()))
        );
        assert_eq!(f.session_scope("tv"), None);
        assert_eq!(f.session_scope("plain"), None);
    }

    #[test]
    fn display_names_parts_in_operator_words() {
        let f = inline_config("output");
        assert_eq!(f.display("stream tv~source, input a"), "stream tv, input a");
        assert_eq!(f.display("from tv~sd."), "from tv (rendition sd).");
        assert_eq!(f.display("xtv~source stays"), "xtv~source stays");
        assert_eq!(f.display("plain text"), "plain text");
    }
}
