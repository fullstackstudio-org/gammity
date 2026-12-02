//! `GET /sources?kind=gammity&q=`: one searchable catalogue of the streams this server can
//! pull from other gammity servers (task 15.4, amendment of 16.14): the other nodes of its
//! cluster (from the catalogues the heartbeat follows) and its link upstreams (their
//! catalogues, read through the link and cached for 5 s), each with the health of its
//! provider. The new-stream wizard picks a channel from it.
//!
//! The answer names streams and providers only: no URL, address, key or error text of a
//! request reaches the caller (any role that may read the API may read it).

use std::time::Duration;

use axum::extract::{Query, State};
use axum::http::StatusCode;
use axum::response::Response;
use futures_util::future::join_all;
use serde::Deserialize;

use crate::ApiState;
use crate::dto::{Catalogue, LinkCatalogueEntry, SourceCatalogue, SourceEntry, SourceProvider};
use crate::router::{fail, ok};

/// The only kind there is so far.
pub const KIND_GAMMITY: &str = "gammity";
/// Most entries of one answer.
pub const MAX_SOURCES: usize = 2000;
/// Longest search text.
const MAX_QUERY: usize = 200;
/// Longest wait for the catalogue of one upstream.
const UPSTREAM_TIMEOUT: Duration = Duration::from_secs(4);

/// The query of `GET /sources`.
#[derive(Debug, Deserialize)]
pub(crate) struct SourcesQuery {
    /// The kind of source (`gammity`, the default).
    kind: Option<String>,
    /// Search text: matches the stream id, name, category, codecs and the provider id.
    q: Option<String>,
}

/// What is known of one provider before merging.
#[derive(Debug, Clone)]
pub struct ProviderFacts {
    /// Node or upstream id.
    pub id: String,
    /// `node` or `upstream`.
    pub kind: &'static str,
    /// Its health (`up`, `down`, `suspect`, `connecting`, `unauthorized`, ...).
    pub state: String,
    /// Why its streams are not listed, in words without addresses.
    pub error: Option<String>,
}

/// The streams of one provider before merging.
#[derive(Debug, Clone)]
pub enum ProviderStreams {
    /// A cluster node's catalogue (`None` while it was not read).
    Node(Option<Catalogue>),
    /// A link upstream's catalogue.
    Upstream(Vec<LinkCatalogueEntry>),
}

/// Whether `entry` matches the lower-case search words of `q` (every word somewhere).
fn matches(entry: &SourceEntry, words: &[String]) -> bool {
    if words.is_empty() {
        return true;
    }
    let haystack = format!(
        "{} {} {} {} {}",
        entry.stream,
        entry.name.as_deref().unwrap_or(""),
        entry.category.as_deref().unwrap_or(""),
        entry.provider,
        entry.codecs.join(" ")
    )
    .to_lowercase();
    words.iter().all(|w| haystack.contains(w.as_str()))
}

/// Merges the catalogues of `providers` into one answer filtered by `q` (pure).
#[must_use]
pub fn merge(providers: Vec<(ProviderFacts, ProviderStreams)>, q: &str) -> SourceCatalogue {
    let words: Vec<String> = q
        .split_whitespace()
        .map(str::to_lowercase)
        .filter(|w| !w.is_empty())
        .collect();
    let mut sources: Vec<SourceEntry> = Vec::new();
    let mut listed: Vec<SourceProvider> = Vec::new();
    let mut truncated = false;
    for (facts, streams) in providers {
        let usable = facts.state == "up";
        let entries: Vec<SourceEntry> = match streams {
            ProviderStreams::Node(catalogue) => catalogue
                .map(|c| c.streams)
                .unwrap_or_default()
                .into_iter()
                // The parts of streams that are transcoded inline (AD-75) are in a node's
                // catalogue for the stage pulls of the cluster, not to be picked as a source.
                .filter(|e| gammity_config::inline::split_part(&e.id).is_none())
                .map(|e| SourceEntry {
                    stream: e.id,
                    name: Some(e.name).filter(|n| !n.is_empty()),
                    category: e.category,
                    provider: facts.id.clone(),
                    provider_kind: facts.kind.to_owned(),
                    provider_state: facts.state.clone(),
                    on_air: e.on_air && usable,
                    state: Some(e.state),
                    stage: Some(e.stage),
                    codecs: e.codecs,
                    transports: vec!["cluster".to_owned()],
                })
                .collect(),
            ProviderStreams::Upstream(list) => list
                .into_iter()
                .map(|e| SourceEntry {
                    stream: e.id,
                    name: e.name,
                    category: e.category,
                    provider: facts.id.clone(),
                    provider_kind: facts.kind.to_owned(),
                    provider_state: facts.state.clone(),
                    on_air: e.on_air && usable,
                    state: None,
                    stage: None,
                    codecs: e.codecs,
                    transports: vec!["http".to_owned()],
                })
                .collect(),
        };
        listed.push(SourceProvider {
            id: facts.id.clone(),
            kind: facts.kind.to_owned(),
            state: facts.state.clone(),
            streams: u32::try_from(entries.len()).unwrap_or(u32::MAX),
            error: facts.error,
        });
        for e in entries {
            if !matches(&e, &words) {
                continue;
            }
            if sources.len() >= MAX_SOURCES {
                truncated = true;
                break;
            }
            sources.push(e);
        }
    }
    let key = |e: &SourceEntry| {
        (
            e.name.as_deref().unwrap_or(&e.stream).to_lowercase(),
            e.stream.clone(),
            e.provider.clone(),
        )
    };
    sources.sort_by_key(key);
    SourceCatalogue {
        kind: KIND_GAMMITY.to_owned(),
        sources,
        providers: listed,
        truncated,
    }
}

/// `GET /sources`.
pub(crate) async fn list(
    State(api): State<ApiState>,
    Query(query): Query<SourcesQuery>,
) -> Response {
    let kind = query.kind.as_deref().unwrap_or(KIND_GAMMITY);
    if kind != KIND_GAMMITY {
        return fail(
            StatusCode::BAD_REQUEST,
            "unknown_kind",
            &format!("unknown source kind {kind:?}: the only kind is \"gammity\""),
            &[],
        );
    }
    let q = query.q.unwrap_or_default();
    if q.len() > MAX_QUERY {
        return fail(
            StatusCode::BAD_REQUEST,
            "query_too_long",
            &format!("the search text is longer than {MAX_QUERY} characters"),
            &[],
        );
    }
    let mut providers: Vec<(ProviderFacts, ProviderStreams)> = Vec::new();
    // The other nodes of the cluster, from the catalogues the heartbeat keeps.
    if let Some(cluster) = api.cluster() {
        let current = cluster.current();
        let view = cluster.view();
        for node in current.nodes.iter().filter(|n| n.id != current.id) {
            let peer = view.peer(&node.id);
            let state = peer.map_or(crate::dto::NodeState::Down, |p| p.state);
            let catalogue = peer.and_then(|p| p.catalogue.as_deref().cloned());
            let error = catalogue
                .is_none()
                .then(|| "its catalogue was not read yet".to_owned());
            providers.push((
                ProviderFacts {
                    id: node.id.clone(),
                    kind: "node",
                    state: state.as_str().to_owned(),
                    error,
                },
                ProviderStreams::Node(catalogue),
            ));
        }
    }
    // The link upstreams (not the implicit ones of the cluster nodes).
    let config = api.config().config();
    let link = api.link().state().clone();
    let ids: Vec<String> = config
        .link
        .upstreams
        .iter()
        .filter(|u| u.enabled)
        .map(|u| u.id.clone())
        .collect();
    let reads = ids.into_iter().map(|id| {
        let link = link.clone();
        async move {
            let read = tokio::time::timeout(UPSTREAM_TIMEOUT, link.catalogue_of(&id)).await;
            let state = link
                .upstream(&id)
                .map_or("connecting", |u| u.state().0.as_str())
                .to_owned();
            (id, state, read)
        }
    });
    for (id, state, read) in join_all(reads).await {
        let (streams, error) = match read {
            Ok(Ok(Some(c))) => (c.streams.clone(), None),
            Ok(Ok(None)) => (Vec::new(), Some("the upstream is not running".to_owned())),
            Ok(Err(_)) => (
                Vec::new(),
                Some(format!(
                    "its catalogue cannot be read (the upstream is {state})"
                )),
            ),
            Err(_) => (
                Vec::new(),
                Some("reading its catalogue took too long".to_owned()),
            ),
        };
        providers.push((
            ProviderFacts {
                id,
                kind: "upstream",
                state,
                error,
            },
            ProviderStreams::Upstream(streams),
        ));
    }
    ok(&api, &merge(providers, &q))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::dto::CatalogueEntry;

    fn node(
        id: &str,
        state: &str,
        entries: &[(&str, &str, bool)],
    ) -> (ProviderFacts, ProviderStreams) {
        (
            ProviderFacts {
                id: id.to_owned(),
                kind: "node",
                state: state.to_owned(),
                error: None,
            },
            ProviderStreams::Node(Some(Catalogue {
                generation: 1,
                streams: entries
                    .iter()
                    .map(|(sid, name, on_air)| CatalogueEntry {
                        id: (*sid).to_owned(),
                        stage: "local".to_owned(),
                        name: (*name).to_owned(),
                        state: if *on_air { "onair" } else { "idle" }.to_owned(),
                        on_air: *on_air,
                        codecs: vec!["h264".to_owned(), "aac".to_owned()],
                        ..CatalogueEntry::default()
                    })
                    .collect(),
            })),
        )
    }

    fn upstream(id: &str, entries: &[(&str, &str)]) -> (ProviderFacts, ProviderStreams) {
        (
            ProviderFacts {
                id: id.to_owned(),
                kind: "upstream",
                state: "up".to_owned(),
                error: None,
            },
            ProviderStreams::Upstream(
                entries
                    .iter()
                    .map(|(sid, name)| LinkCatalogueEntry {
                        id: (*sid).to_owned(),
                        name: Some((*name).to_owned()),
                        on_air: true,
                        codecs: vec!["hevc".to_owned()],
                        ..LinkCatalogueEntry::default()
                    })
                    .collect(),
            ),
        )
    }

    #[test]
    fn nodes_and_upstreams_are_merged_and_sorted_by_name() {
        let c = merge(
            vec![
                node("n1", "up", &[("ch2", "Beta", true), ("ch1", "Alpha", true)]),
                upstream("hq", &[("news", "Alpha News")]),
            ],
            "",
        );
        let rows: Vec<(&str, &str, &str)> = c
            .sources
            .iter()
            .map(|e| {
                (
                    e.stream.as_str(),
                    e.provider.as_str(),
                    e.provider_kind.as_str(),
                )
            })
            .collect();
        assert_eq!(
            rows,
            [
                ("ch1", "n1", "node"),
                ("news", "hq", "upstream"),
                ("ch2", "n1", "node")
            ]
        );
        assert_eq!(c.sources[0].transports, ["cluster"]);
        assert_eq!(c.sources[1].transports, ["http"]);
        assert_eq!(c.sources[0].codecs, ["h264", "aac"]);
        assert_eq!(c.providers.len(), 2);
        assert_eq!(c.providers[0].streams, 2);
        assert!(!c.truncated);
    }

    #[test]
    fn the_search_matches_every_word_anywhere() {
        let providers = vec![
            node(
                "n1",
                "up",
                &[("ch1", "Sport One", true), ("ch2", "News", true)],
            ),
            upstream("hq", &[("s2", "Sport Two")]),
        ];
        let c = merge(providers.clone(), "sport");
        assert_eq!(c.sources.len(), 2);
        let c = merge(providers.clone(), "SPORT hq");
        assert_eq!(c.sources.len(), 1);
        assert_eq!(c.sources[0].stream, "s2");
        let c = merge(providers.clone(), "hevc");
        assert_eq!(c.sources.len(), 1, "codecs are searched");
        let c = merge(providers, "nothing-like-this");
        assert!(c.sources.is_empty());
        assert_eq!(
            c.providers.len(),
            2,
            "providers are listed whatever the search"
        );
    }

    #[test]
    fn a_provider_that_is_not_up_shows_its_streams_off_air() {
        let c = merge(vec![node("n1", "down", &[("ch1", "One", true)])], "");
        assert_eq!(c.sources[0].provider_state, "down");
        assert!(!c.sources[0].on_air);
    }

    #[test]
    fn the_answer_holds_no_address() {
        let c = merge(
            vec![
                node("n1", "up", &[("ch1", "One", true)]),
                upstream("hq", &[("news", "News")]),
            ],
            "",
        );
        let text = serde_json::to_string(&c).unwrap_or_default();
        for word in ["url", "http://", "https://", "key", "secret", "address"] {
            assert!(!text.contains(word), "{word} in {text}");
        }
    }
}
