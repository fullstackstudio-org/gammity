//! The subscriber's side of the mirrored preview (AD-72 point 7, task 15L.7): a preview output
//! with `source: "link"` makes no picture, it shows the one of the upstream.
//!
//! The relay is what such an output asks ([`gammity_output::PreviewRelay`]) when a viewer or
//! the dashboard asks for the picture. It never fetches on its own: no request, no traffic.
//!
//! - **Which upstream.** The upstream of the active `gammity` input of the stream, else of the
//!   first input (in config order) whose cached descriptor has a `preview` block. A stream
//!   whose known descriptors have none answers [`RelayAnswer::Disabled`]; a stream none of
//!   whose upstreams has told about it yet answers [`RelayAnswer::Unavailable`].
//! - **Cache.** One entry per (upstream, stream id at the upstream): the picture of one
//!   stream is never served for another. A picture is current for the upstream's
//!   `interval_s` (at least [`MIN_CACHE`]); after that one conditional request
//!   (`If-None-Match`) asks whether it changed, and a `304` makes the picture current again.
//! - **Single flight.** Requests that arrive while a fetch is under way wait for that fetch
//!   and share its outcome, so any number of viewers cost one request to the upstream per
//!   cache time, also when the upstream fails (a failure is not retried for
//!   [`FAILURE_REUSE`]).
//! - **Stale on error.** When a fetch fails the last picture is served (marked stale) for up
//!   to [`STALE_INTERVALS`] cache times after it was last known to be current, then the
//!   answer is "unavailable". A `404`/`403` from the upstream means it has no preview (for
//!   this server) any more: the answer is "disabled" at once and the picture is dropped.
//! - **Only JPEGs.** A body that is not a complete JPEG (or is larger than the link's limit)
//!   is refused and never cached, so a broken upstream cannot put anything else in front of
//!   a viewer.

use std::collections::HashMap;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::Duration;

use async_trait::async_trait;
use gammity_config::ConfigStore;
use gammity_config::model::Input;
use gammity_core::StreamId;
use gammity_output::preview::is_jpeg;
use gammity_output::{PreviewImage, RelayAnswer};
use tokio::time::Instant;

use super::client::PREVIEW_LIMIT;
use super::state::{LinkState, classify};
use crate::peer::client::FetchError;

/// The shortest time a picture is current, whatever the upstream's interval says.
pub const MIN_CACHE: Duration = Duration::from_secs(2);
/// How many cache times a picture is still served after the upstream stopped answering.
pub const STALE_INTERVALS: u32 = 5;
/// How long a failed fetch is reused for requests that arrive after it (the upstream is not
/// asked more often than that while it fails).
pub const FAILURE_REUSE: Duration = Duration::from_secs(1);
/// An entry nobody asked for during this time is dropped when another entry is added.
const IDLE_DROP: Duration = Duration::from_secs(600);

/// Which picture: the upstream and the stream id at the upstream.
type Key = (String, String);

/// Why the last fetch of an entry failed.
#[derive(Debug, Clone)]
enum Failure {
    /// The upstream has no preview for this server.
    Gone,
    /// The fetch failed; the text is for people.
    Error(String),
}

#[derive(Debug, Default)]
struct Slot {
    /// The picture and the entity tag the upstream gave it.
    picture: Option<(Arc<PreviewImage>, Option<String>)>,
    /// When the picture was last known to be the upstream's current one.
    current_at: Option<Instant>,
    /// The last failure and when it happened (cleared by a success).
    failure: Option<(Instant, Failure)>,
}

#[derive(Debug)]
struct Entry {
    slot: tokio::sync::Mutex<Slot>,
    /// Counts finished attempts: a request that waited for the lock and sees it moved knows
    /// someone else asked the upstream meanwhile.
    attempts: AtomicU64,
    used: Mutex<Instant>,
}

impl Entry {
    fn new() -> Self {
        Self {
            slot: tokio::sync::Mutex::new(Slot::default()),
            attempts: AtomicU64::new(0),
            used: Mutex::new(Instant::now()),
        }
    }

    fn touch(&self) {
        *self.used.lock().unwrap_or_else(PoisonError::into_inner) = Instant::now();
    }

    fn idle(&self) -> Duration {
        self.used
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .elapsed()
    }
}

/// Where a stream's picture comes from.
enum Resolution {
    Source {
        upstream: String,
        upstream_stream: String,
        cache: Duration,
    },
    Disabled,
    Unavailable(String),
}

/// The relay of the pictures of the upstreams of a [`LinkState`].
#[derive(Debug)]
pub struct PreviewRelay {
    state: LinkState,
    store: ConfigStore,
    entries: Mutex<HashMap<Key, Arc<Entry>>>,
}

impl PreviewRelay {
    /// A relay over `state`; `store` gives the effective config (the `gammity` inputs of the
    /// streams).
    #[must_use]
    pub fn new(state: LinkState, store: ConfigStore) -> Self {
        Self {
            state,
            store,
            entries: Mutex::new(HashMap::new()),
        }
    }

    fn entries(&self) -> MutexGuard<'_, HashMap<Key, Arc<Entry>>> {
        self.entries.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// Entries kept (for tests).
    #[must_use]
    pub fn len(&self) -> usize {
        self.entries().len()
    }

    /// Whether nothing is kept.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }

    fn entry(&self, key: Key) -> Arc<Entry> {
        let mut entries = self.entries();
        if let Some(e) = entries.get(&key) {
            e.touch();
            return Arc::clone(e);
        }
        // A new picture: let go of the ones nobody has asked for in a long time.
        entries.retain(|_, e| Arc::strong_count(e) > 1 || e.idle() < IDLE_DROP);
        let entry = Arc::new(Entry::new());
        entries.insert(key, Arc::clone(&entry));
        entry
    }

    /// The upstream that provides the picture of `stream`.
    fn resolve(&self, stream: &str) -> Resolution {
        let config = self.store.effective();
        let Some(configured) = config.stream(stream) else {
            return Resolution::Unavailable("the stream is not configured".to_owned());
        };
        // The `gammity` inputs in config order: input id, providers, stream id at the upstream.
        let inputs: Vec<(&str, Vec<String>, &str)> = configured
            .inputs
            .iter()
            .filter_map(|i| match i {
                Input::Gammity(g) if g.enabled => Some((
                    g.id.as_str(),
                    g.providers_in(stream, &config),
                    g.upstream_stream(stream),
                )),
                _ => None,
            })
            .collect();
        if inputs.is_empty() {
            return Resolution::Unavailable("the stream has no gammity input".to_owned());
        }
        let mut told = false;
        let mut look = |provider: &str, at: &str| -> Option<Resolution> {
            let d = self.state.upstream(provider)?.descriptor(at)?;
            told = true;
            let block = d.preview.as_ref()?;
            Some(Resolution::Source {
                upstream: provider.to_owned(),
                upstream_stream: at.to_owned(),
                cache: Duration::from_secs(u64::from(block.interval_s)).max(MIN_CACHE),
            })
        };
        // The upstream the stream is pulled from now...
        for (input, _, at) in &inputs {
            if let Some(active) = self.state.active_provider(stream, input)
                && let Some(found) = look(&active, at)
            {
                return found;
            }
        }
        // ...else the first one that has a picture.
        for (_, providers, at) in &inputs {
            for provider in providers {
                if let Some(found) = look(provider, at) {
                    return found;
                }
            }
        }
        if told {
            Resolution::Disabled
        } else {
            Resolution::Unavailable("no upstream has told about the stream yet".to_owned())
        }
    }

    /// What `slot` answers at `now` without asking the upstream: the picture while it is
    /// current, else the failure it ended with (a stale picture within the window).
    fn from_slot(slot: &Slot, cache: Duration, now: Instant) -> Option<RelayAnswer> {
        let image = slot.picture.as_ref().map(|(i, _)| Arc::clone(i));
        let age = slot.current_at.map(|at| now.saturating_duration_since(at));
        if let (Some(image), Some(age), None) = (&image, age, &slot.failure)
            && age < cache
        {
            return Some(RelayAnswer::Image {
                image: Arc::clone(image),
                stale: false,
            });
        }
        let (_, failure) = slot.failure.as_ref()?;
        Some(match failure {
            Failure::Gone => RelayAnswer::Disabled,
            Failure::Error(why) => match (image, age) {
                (Some(image), Some(age)) if age <= cache * STALE_INTERVALS => {
                    RelayAnswer::Image { image, stale: true }
                }
                _ => RelayAnswer::Unavailable(why.clone()),
            },
        })
    }

    /// One conditional request to `upstream`; updates `slot`.
    async fn ask(&self, upstream: &str, at: &str, slot: &mut Slot) {
        let now = Instant::now();
        let Some(api) = self.state.upstream(upstream).and_then(|u| u.api()) else {
            let why = match self.state.upstream(upstream).map(|u| u.state()) {
                Some((state, error)) => error.unwrap_or_else(|| {
                    format!("the upstream \"{upstream}\" is {}", state.as_str())
                }),
                None => format!("the upstream \"{upstream}\" is not running"),
            };
            slot.failure = Some((now, Failure::Error(why)));
            return;
        };
        let etag = slot.picture.as_ref().and_then(|(_, tag)| tag.clone());
        match api.preview(at, etag.as_deref()).await {
            // Unchanged: the picture we have is current again.
            Ok(None) if slot.picture.is_some() => {
                slot.current_at = Some(Instant::now());
                slot.failure = None;
            }
            Ok(None) => {
                slot.failure = Some((
                    Instant::now(),
                    Failure::Error(
                        "the upstream answered 304 for a picture we do not have".to_owned(),
                    ),
                ));
            }
            Ok(Some(fetched)) => {
                let now = Instant::now();
                if fetched.bytes.len() > PREVIEW_LIMIT || !is_jpeg(&fetched.bytes) {
                    tracing::warn!(
                        upstream,
                        "the upstream sent a preview that is not a JPEG of at most {PREVIEW_LIMIT} bytes; it is ignored"
                    );
                    slot.failure = Some((
                        now,
                        Failure::Error("the upstream sent something that is not a JPEG".to_owned()),
                    ));
                    return;
                }
                let same = slot
                    .picture
                    .as_ref()
                    .is_some_and(|(image, _)| image.bytes == fetched.bytes);
                let image = match &slot.picture {
                    Some((image, _)) if same => Arc::clone(image),
                    _ => Arc::new(PreviewImage::from_jpeg(fetched.bytes)),
                };
                slot.picture = Some((image, fetched.etag));
                slot.current_at = Some(now);
                slot.failure = None;
            }
            Err(e) => {
                let failure = match e.signed_status() {
                    // The upstream has no preview for this server (any more).
                    Some(403 | 404) => {
                        slot.picture = None;
                        slot.current_at = None;
                        Failure::Gone
                    }
                    _ => Failure::Error(describe(&e)),
                };
                slot.failure = Some((Instant::now(), failure));
            }
        }
    }
}

/// A message for people; never holds a key.
fn describe(e: &FetchError) -> String {
    // The client reads every signed 503 as "busy": for a picture that also means the
    // upstream has none to give yet (its first one, or its ffmpeg is missing).
    if matches!(e, FetchError::Busy) {
        return "the upstream cannot give a picture right now (busy, or no picture yet)".to_owned();
    }
    match e.signed_status() {
        Some(code) => format!("the upstream answered HTTP {code}"),
        None => classify(e).1,
    }
}

#[async_trait]
impl gammity_output::PreviewRelay for PreviewRelay {
    async fn fetch(&self, stream: &StreamId) -> RelayAnswer {
        let (upstream, at, cache) = match self.resolve(stream.as_str()) {
            Resolution::Source {
                upstream,
                upstream_stream,
                cache,
            } => (upstream, upstream_stream, cache),
            Resolution::Disabled => return RelayAnswer::Disabled,
            Resolution::Unavailable(why) => return RelayAnswer::Unavailable(why),
        };
        let entry = self.entry((upstream.clone(), at.clone()));
        let attempts = entry.attempts.load(Ordering::Acquire);
        // One request at a time per picture: the others wait here and share the outcome.
        let mut slot = entry.slot.lock().await;
        let now = Instant::now();
        let current = slot.failure.is_none()
            && slot
                .current_at
                .is_some_and(|at| now.saturating_duration_since(at) < cache);
        let someone_asked = entry.attempts.load(Ordering::Acquire) != attempts;
        let failed_just_now = slot
            .failure
            .as_ref()
            .is_some_and(|(when, _)| now.saturating_duration_since(*when) < FAILURE_REUSE);
        if !current && !someone_asked && !failed_just_now {
            self.ask(&upstream, &at, &mut slot).await;
            entry.attempts.fetch_add(1, Ordering::Release);
        }
        Self::from_slot(&slot, cache, Instant::now())
            .unwrap_or_else(|| RelayAnswer::Unavailable("no picture could be fetched".to_owned()))
    }
}

#[cfg(test)]
#[path = "preview_relay_tests.rs"]
mod tests;
