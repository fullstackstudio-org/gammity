//! `GET /link/v1/epg.xml.gz` (AD-72 point 7, task 15L.6): the programme guide of the streams a
//! peer may see, as one XMLTV document.
//!
//! The document holds the channels of the streams that are visible to the peer, whose
//! effective share has `epg` and that have an `epg` section; the channel id is the stream id
//! (so the subscriber needs no mapping) and the display name the name of the stream (with the
//! `meta` share; else the name of the guide channel). A stream outside the peer's grant or
//! share is never in it: of the channels of the guide only those a visible stream uses are
//! written, and a channel that two streams use is written once per stream.
//!
//! It is built by the export builder ([`gammity_epg::export`]) from a spec made of that
//! channel set, off the request path (blocking pool), and kept per **distinct channel set**:
//! two peers that see the same streams share one document. At most [`MAX_DOCUMENTS`] sets
//! are kept (least recently used out). A document is rebuilt when the guide store changed,
//! but at most once a minute per set, so a busy guide (an `eit` source publishes every few
//! seconds) costs one build a minute however many peers ask; a document built while one of
//! its sources had not loaded yet is rebuilt as soon as the store moves (after
//! [`INCOMPLETE_REBUILD`]), so the first answer after a start does not stay empty for a
//! minute.
//!
//! The `ETag` is the digest of the document; `If-None-Match` answers `304`. The answer is
//! signed over the literal `streaming` (the route policy of the endpoint): its integrity is
//! the job of TLS, like the transport stream's. A subscriber learns that the guide moved from
//! the `epg_revision` of the watch answer (and `epg.revision` of the descriptor).

use std::collections::{BTreeMap, hash_map::DefaultHasher};
use std::hash::{Hash, Hasher};
use std::sync::{Arc, Mutex, PoisonError};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use axum::Extension;
use axum::body::{Body, Bytes};
use axum::extract::{Request, State};
use axum::http::{HeaderMap, HeaderValue, StatusCode, header};
use axum::response::Response;
use gammity_config::model::{Config, LinkPeer, LinkShare};
use gammity_epg::EpgStore;
use gammity_epg::export::{self, ExportSpec, StreamLink};
use gammity_epg::store::SourceState;

use super::grants;
use super::not_found;
use crate::ApiState;
use crate::peer::{PeerSender, refuse};

/// Most documents kept (one per distinct channel set).
pub const MAX_DOCUMENTS: usize = 16;
/// The shortest time between two builds of one document because the guide store changed.
pub const REBUILD_MIN: Duration = Duration::from_secs(60);
/// The shortest time before a document that was built with an unloaded source is built again.
pub const INCOMPLETE_REBUILD: Duration = Duration::from_secs(2);
/// Days of programmes when no stream of the set says otherwise.
const DEFAULT_DAYS: u32 = 3;
/// The largest number of days an export holds.
const MAX_DAYS: u32 = 14;

/// The channels of the streams `peer` may read the guide of, ordered by stream id: every
/// enabled stream that exists for the peer, whose effective share has `epg` and that has an
/// `epg` section. The channel of a stream is written under the stream's id.
#[must_use]
pub fn channel_set(config: &Config, peer: &LinkPeer) -> Vec<StreamLink> {
    let mut links: Vec<StreamLink> = config
        .streams
        .iter()
        .filter(|s| grants::visible(peer, s))
        .filter_map(|s| {
            let share = grants::share(peer, s, grants::facilities(s));
            if !share.contains(LinkShare::Epg) {
                return None;
            }
            let epg = s.epg.as_ref()?;
            Some(StreamLink {
                stream: s.id.clone(),
                source: epg.source.clone(),
                channel: epg.channel.clone(),
                xmltv_id: Some(s.id.clone()),
                // The name of the stream is metadata: only with the `meta` share.
                name: s.name.clone().filter(|_| share.contains(LinkShare::Meta)),
            })
        })
        .collect();
    links.sort_by(|a, b| a.stream.cmp(&b.stream));
    links
}

/// The days of programmes the document of `links` holds: the longest schedule any stream of
/// the set offers.
fn days_of(config: &Config, links: &[StreamLink]) -> u32 {
    links
        .iter()
        .filter_map(|l| config.stream(&l.stream)?.epg.as_ref())
        .map(|e| e.resolve(&config.epg.defaults).schedule_days)
        .max()
        .unwrap_or(DEFAULT_DAYS)
        .clamp(1, MAX_DAYS)
}

/// One built document.
#[derive(Debug, Clone)]
pub struct Document {
    /// The gzip-compressed XMLTV.
    pub gz: Bytes,
    /// The entity tag (quoted).
    pub etag: String,
}

/// Identifies a channel set (and its window).
type Key = u64;

fn key_of(links: &[StreamLink], days: u32) -> Key {
    let mut h = DefaultHasher::new();
    days.hash(&mut h);
    for l in links {
        (&l.stream, &l.source, &l.channel).hash(&mut h);
    }
    h.finish()
}

#[derive(Debug)]
struct Entry {
    document: Arc<Document>,
    /// The guide store counter the document was built at.
    counter: u64,
    built: Instant,
    /// Every source of the set had loaded (or failed) when it was built.
    complete: bool,
    used: u64,
}

#[derive(Debug, Default)]
struct Cache {
    entries: BTreeMap<Key, Entry>,
    tick: u64,
}

/// The documents of the guide, per distinct channel set.
#[derive(Debug)]
pub struct EpgDocs {
    /// The shortest time between two builds of one document caused by a changed guide.
    rebuild_min: Duration,
    cache: Mutex<Cache>,
    /// Builds run one at a time: a burst of peers costs one build per distinct set.
    gate: tokio::sync::Mutex<()>,
}

/// Why a document could not be made.
#[derive(Debug, PartialEq, Eq)]
pub enum BuildError {
    /// The build failed.
    Failed(String),
}

impl Default for EpgDocs {
    fn default() -> Self {
        Self::with_rebuild_min(REBUILD_MIN)
    }
}

impl EpgDocs {
    /// Documents that are rebuilt at most once per `rebuild_min`.
    #[must_use]
    pub fn with_rebuild_min(rebuild_min: Duration) -> Self {
        Self {
            rebuild_min,
            cache: Mutex::default(),
            gate: tokio::sync::Mutex::default(),
        }
    }

    /// The documents kept (for tests).
    #[must_use]
    pub fn len(&self) -> usize {
        self.lock().entries.len()
    }

    /// Whether nothing is kept.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, Cache> {
        self.cache.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// The cached document of `key` while it is current: built for the store as it is, or
    /// (rate limit) built less than [`REBUILD_MIN`] ago.
    fn current(&self, key: Key, counter: u64, now: Instant) -> Option<Arc<Document>> {
        let mut cache = self.lock();
        cache.tick += 1;
        let tick = cache.tick;
        let e = cache.entries.get_mut(&key)?;
        let age = now.saturating_duration_since(e.built);
        let fresh = e.counter == counter
            || if e.complete {
                age < self.rebuild_min
            } else {
                age < INCOMPLETE_REBUILD
            };
        fresh.then(|| {
            e.used = tick;
            Arc::clone(&e.document)
        })
    }

    fn insert(&self, key: Key, entry: Entry) {
        let mut cache = self.lock();
        cache.tick += 1;
        let used = cache.tick;
        cache.entries.insert(key, Entry { used, ..entry });
        while cache.entries.len() > MAX_DOCUMENTS {
            let oldest = cache
                .entries
                .iter()
                .min_by_key(|(_, e)| e.used)
                .map(|(k, _)| *k);
            match oldest {
                Some(k) => cache.entries.remove(&k),
                None => break,
            };
        }
    }

    /// The document of `links` for the guide `store`: the cached one while it is current,
    /// else a new one built on the blocking pool. `now` is the clock of the cache.
    ///
    /// # Errors
    ///
    /// When the build fails.
    pub async fn get(
        &self,
        store: &EpgStore,
        links: &[StreamLink],
        days: u32,
        now: Instant,
    ) -> Result<Arc<Document>, BuildError> {
        let key = key_of(links, days);
        let counter = *store.subscribe_changes().borrow();
        if let Some(d) = self.current(key, counter, now) {
            return Ok(d);
        }
        let _build = self.gate.lock().await;
        // Another request may have built it while this one waited.
        let counter = *store.subscribe_changes().borrow();
        if let Some(d) = self.current(key, counter, Instant::now().max(now)) {
            return Ok(d);
        }
        let spec = ExportSpec::for_links("peer", links, days);
        let complete = spec.sources.iter().all(|s| {
            store
                .source(s)
                .is_some_and(|status| status.state != SourceState::Pending)
        });
        let built_store = store.clone();
        let built =
            tokio::task::spawn_blocking(move || export::build(&spec, &built_store, unix_now()))
                .await
                .map_err(|e| BuildError::Failed(e.to_string()))?
                .map_err(|e| BuildError::Failed(e.to_string()))?;
        let document = Arc::new(Document {
            etag: format!("\"{}\"", built.hash),
            gz: built.gz,
        });
        self.insert(
            key,
            Entry {
                document: Arc::clone(&document),
                counter,
                built: Instant::now().max(now),
                complete,
                used: 0,
            },
        );
        Ok(document)
    }
}

fn unix_now() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .ok()
        .and_then(|d| i64::try_from(d.as_secs()).ok())
        .unwrap_or(0)
}

/// Whether `If-None-Match` names `etag` (or everything).
fn not_modified(headers: &HeaderMap, etag: &str) -> bool {
    headers
        .get(header::IF_NONE_MATCH)
        .and_then(|v| v.to_str().ok())
        .is_some_and(|v| {
            v.split(',')
                .map(str::trim)
                .any(|candidate| candidate == "*" || candidate == etag)
        })
}

/// The answer for `document`: `304` when the request already has it.
#[must_use]
pub fn respond(headers: &HeaderMap, document: &Document) -> Response {
    let not_changed = not_modified(headers, &document.etag);
    let mut r = Response::new(if not_changed {
        Body::empty()
    } else {
        Body::from(document.gz.clone())
    });
    *r.status_mut() = if not_changed {
        StatusCode::NOT_MODIFIED
    } else {
        StatusCode::OK
    };
    let h = r.headers_mut();
    if let Ok(v) = HeaderValue::from_str(&document.etag) {
        h.insert(header::ETAG, v);
    }
    if !not_changed {
        h.insert(
            header::CONTENT_TYPE,
            HeaderValue::from_static("application/gzip"),
        );
    }
    r
}

/// `GET /link/v1/epg.xml.gz`.
pub(crate) async fn serve(
    State(api): State<ApiState>,
    Extension(sender): Extension<PeerSender>,
    request: Request,
) -> Response {
    let link = api.link();
    let config = api.config().config();
    let Some(peer) = grants::peer(&config, &sender.0) else {
        return not_found();
    };
    let peer = &*peer;
    let Some(epg) = api.epg() else {
        return not_found();
    };
    let links = channel_set(&config, peer);
    if links.is_empty() {
        // Nothing of the peer's streams has a guide it may read: the route does not exist
        // for it (like a stream outside the grant).
        return not_found();
    }
    let days = days_of(&config, &links);
    match link
        .inner
        .epg_docs
        .get(epg.store(), &links, days, Instant::now())
        .await
    {
        Ok(document) => respond(request.headers(), &document),
        Err(BuildError::Failed(e)) => {
            tracing::error!("the guide document for a link peer cannot be made: {e}");
            refuse(
                StatusCode::INTERNAL_SERVER_ERROR,
                "epg",
                "the guide cannot be made",
            )
        }
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used)]
mod tests {
    use std::io::Read;

    use gammity_config::model::EpgSourceType;
    use gammity_epg::model::{Channel, ChannelSnapshot, LangText, Programme};
    use gammity_epg::store::{SourceData, SourceInfo};

    use super::*;

    const KEY: &str = "0123456789abcdef0123456789abcdef";

    fn config(peers: &str) -> Config {
        let epg = |source: &str, channel: &str| {
            format!(r#""epg": {{ "source": "{source}", "channel": "{channel}" }}"#)
        };
        let input =
            r#""inputs": [{ "type": "udp", "id": "in", "address": "239.0.0.1", "port": 1234 }]"#;
        let json = format!(
            r#"{{ "version": 1,
              "epg": {{ "sources": [{{ "id": "x", "path": "/e.xml" }}, {{ "id": "y", "path": "/f.xml" }}] }},
              "link": {{ "peers": {peers} }},
              "streams": [
                {{ "id": "one", "name": "Stream One", {input}, "outputs": [{{ "type": "link", "id": "link" }}], {} }},
                {{ "id": "two", {input}, "outputs": [{{ "type": "link", "id": "link" }}], {} }},
                {{ "id": "noshare", {input}, "outputs": [{{ "type": "link", "id": "link", "share": ["ts", "meta"] }}], {} }},
                {{ "id": "noguide", {input}, "outputs": [{{ "type": "link", "id": "link" }}] }},
                {{ "id": "unlinked", {input}, {} }},
                {{ "id": "off", "enabled": false, {input}, "outputs": [{{ "type": "link", "id": "link" }}], {} }}
              ] }}"#,
            epg("x", "shared"),
            epg("x", "shared"),
            epg("x", "other"),
            epg("y", "u"),
            epg("y", "o"),
        );
        gammity_config::load_str(&json).unwrap().config
    }

    fn peers() -> String {
        format!(
            r#"[{{ "id": "a", "key": "{KEY}" }},
                {{ "id": "narrow", "key": "{KEY}", "streams": {{ "ids": ["one"] }} }},
                {{ "id": "noepg", "key": "{KEY}", "share": ["ts", "meta"] }},
                {{ "id": "all", "key": "{KEY}", "streams": "all" }}]"#
        )
    }

    fn ids(links: &[StreamLink]) -> Vec<&str> {
        links.iter().map(|l| l.stream.as_str()).collect()
    }

    #[test]
    fn a_peer_gets_the_streams_it_may_see_with_the_epg_share() {
        let c = config(&peers());
        let set = |peer: &str| channel_set(&c, c.link.peer(peer).unwrap());
        // `linked` peers: streams with a link output, not disabled, whose link output keeps
        // the epg share, with a guide.
        assert_eq!(ids(&set("a")), vec!["one", "two"]);
        // A selector grant.
        assert_eq!(ids(&set("narrow")), vec!["one"]);
        // A peer without the epg share gets nothing at all.
        assert!(set("noepg").is_empty());
        // `all` reaches streams without a link output, but never a disabled stream, a stream
        // without a guide or one whose link output narrows the share.
        assert_eq!(ids(&set("all")), vec!["one", "two", "unlinked"]);
        // Every channel is written under the id of its stream.
        assert!(
            set("a")
                .iter()
                .all(|l| l.xmltv_id.as_deref() == Some(&l.stream))
        );
    }

    fn snapshot(id: &str, title: &str) -> ChannelSnapshot {
        let text = |t: &str| LangText {
            lang: None,
            text: t.into(),
        };
        ChannelSnapshot {
            channel: Channel {
                id: Arc::from(id),
                display_names: Box::new([text(&format!("Name of {id}"))]),
                icon: None,
                service: None,
            },
            programmes: vec![Programme {
                channel: Arc::from(id),
                start: unix_now(),
                stop: unix_now() + 3600,
                titles: Box::new([text(title)]),
                sub_titles: Box::default(),
                descs: Box::default(),
                categories: Box::default(),
                rating: None,
                episode_nums: Box::default(),
            }]
            .into(),
        }
    }

    fn store(titles: &[(&str, &str)]) -> EpgStore {
        let store = EpgStore::new();
        for source in ["x", "y"] {
            store.register(SourceInfo {
                id: source.into(),
                kind: EpgSourceType::Xmltv,
                location: String::new(),
                refresh_s: 60,
            });
        }
        publish(&store, titles);
        store
    }

    fn publish(store: &EpgStore, titles: &[(&str, &str)]) {
        store.publish(
            "x",
            SourceData::from_snapshots(titles.iter().map(|(c, t)| snapshot(c, t)).collect()),
            vec![],
            1,
        );
    }

    fn plain(d: &Document) -> String {
        let mut s = String::new();
        flate2::read::GzDecoder::new(&d.gz[..])
            .read_to_string(&mut s)
            .unwrap();
        s
    }

    #[tokio::test]
    async fn the_document_holds_exactly_the_channel_set_under_the_stream_ids() {
        let c = config(&peers());
        let store = store(&[("shared", "News"), ("other", "Secret"), ("zzz", "Unused")]);
        let docs = EpgDocs::default();
        let links = channel_set(&c, c.link.peer("a").unwrap());
        let d = docs
            .get(&store, &links, days_of(&c, &links), Instant::now())
            .await
            .unwrap();
        let xml = plain(&d);
        // The channel shared by `one` and `two` is written once per stream.
        assert!(xml.contains("<channel id=\"one\">"), "{xml}");
        assert!(
            xml.contains(">Stream One<"),
            "the name of the stream: {xml}"
        );
        assert!(xml.contains("<channel id=\"two\">"), "{xml}");
        // Never a channel of a stream outside the grant or share, nor the store's own ids.
        assert!(!xml.contains("noshare") && !xml.contains("Secret"), "{xml}");
        assert!(
            !xml.contains("zzz") && !xml.contains("id=\"shared\""),
            "{xml}"
        );
        assert!(xml.contains("News"), "{xml}");
        assert!(!xml.contains("unlinked"), "{xml}");
    }

    #[tokio::test]
    async fn the_etag_gives_a_304_and_follows_the_content() {
        let c = config(&peers());
        let store = store(&[("shared", "News")]);
        let docs = EpgDocs::default();
        let links = channel_set(&c, c.link.peer("a").unwrap());
        let t0 = Instant::now();
        let d = docs.get(&store, &links, 3, t0).await.unwrap();
        let mut headers = HeaderMap::new();
        let r = respond(&headers, &d);
        assert_eq!(r.status(), StatusCode::OK);
        assert_eq!(r.headers()[header::ETAG].to_str().unwrap(), d.etag);
        headers.insert(
            header::IF_NONE_MATCH,
            HeaderValue::from_str(&d.etag).unwrap(),
        );
        let r = respond(&headers, &d);
        assert_eq!(r.status(), StatusCode::NOT_MODIFIED);
        assert_eq!(r.headers()[header::ETAG].to_str().unwrap(), d.etag);
        assert!(
            axum::body::to_bytes(r.into_body(), 16)
                .await
                .unwrap()
                .is_empty()
        );
        headers.insert(header::IF_NONE_MATCH, HeaderValue::from_static("\"other\""));
        assert_eq!(respond(&headers, &d).status(), StatusCode::OK);
        headers.insert(header::IF_NONE_MATCH, HeaderValue::from_static("*"));
        assert_eq!(respond(&headers, &d).status(), StatusCode::NOT_MODIFIED);

        // Different content, after the rate limit: a different tag.
        publish(&store, &[("shared", "Weather")]);
        let later = t0 + REBUILD_MIN + Duration::from_secs(1);
        let d2 = docs.get(&store, &links, 3, later).await.unwrap();
        assert_ne!(d2.etag, d.etag);
    }

    #[tokio::test]
    async fn a_document_is_rebuilt_at_most_once_a_minute() {
        let c = config(&peers());
        let store = store(&[("shared", "News")]);
        let docs = EpgDocs::default();
        let links = channel_set(&c, c.link.peer("a").unwrap());
        let t0 = Instant::now();
        let first = docs.get(&store, &links, 3, t0).await.unwrap();
        // Nothing changed: the same document, whenever it is asked for.
        let same = docs
            .get(&store, &links, 3, t0 + Duration::from_secs(600))
            .await
            .unwrap();
        assert!(Arc::ptr_eq(&first, &same));
        // The store moved: the old document is served for a minute, then a new one.
        publish(&store, &[("shared", "Weather")]);
        let soon = docs
            .get(&store, &links, 3, t0 + Duration::from_secs(30))
            .await
            .unwrap();
        assert!(Arc::ptr_eq(&first, &soon), "rate limited");
        let rebuilt = docs
            .get(&store, &links, 3, t0 + REBUILD_MIN + Duration::from_secs(1))
            .await
            .unwrap();
        assert!(!Arc::ptr_eq(&first, &rebuilt));
    }

    #[tokio::test]
    async fn a_document_built_before_its_source_loaded_is_rebuilt_at_once() {
        let c = config(&peers());
        let store = EpgStore::new();
        store.register(SourceInfo {
            id: "x".into(),
            kind: EpgSourceType::Xmltv,
            location: String::new(),
            refresh_s: 60,
        });
        let docs = EpgDocs::default();
        let links = channel_set(&c, c.link.peer("a").unwrap());
        let t0 = Instant::now();
        let empty = docs.get(&store, &links, 3, t0).await.unwrap();
        assert!(!plain(&empty).contains("<programme"), "{}", plain(&empty));
        publish(&store, &[("shared", "News")]);
        let loaded = docs
            .get(
                &store,
                &links,
                3,
                t0 + INCOMPLETE_REBUILD + Duration::from_secs(1),
            )
            .await
            .unwrap();
        assert!(plain(&loaded).contains("<programme"), "{}", plain(&loaded));
    }

    #[tokio::test]
    async fn at_most_sixteen_documents_are_kept() {
        let c = config(&peers());
        let store = store(&[("shared", "News")]);
        let docs = EpgDocs::default();
        let links = channel_set(&c, c.link.peer("a").unwrap());
        let t0 = Instant::now();
        // Each distinct day count is a distinct document; ask for more than the bound.
        for days in 1..=14 {
            docs.get(&store, &links, days, t0).await.unwrap();
        }
        for set in 0..10 {
            let other = vec![StreamLink {
                stream: format!("s{set}"),
                source: "x".into(),
                channel: "shared".into(),
                xmltv_id: Some(format!("s{set}")),
                name: None,
            }];
            docs.get(&store, &other, 3, t0).await.unwrap();
        }
        assert_eq!(docs.len(), MAX_DOCUMENTS);
        // The one used last is still there.
        let again = docs.get(&store, &links, 14, t0).await.unwrap();
        assert!(Arc::ptr_eq(
            &again,
            &docs.get(&store, &links, 14, t0).await.unwrap()
        ));
    }
}
