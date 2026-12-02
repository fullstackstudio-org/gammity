//! In-memory log ring buffer fed by a `tracing` layer.
//!
//! [`LogBuffer`] keeps the last `logging.ring_size` lines for `GET /logs` and the dashboard
//! and broadcasts every new line to the WebSocket connections. The layer runs inside the
//! logging call, so it only formats the event, takes a short lock to push into the ring and
//! does a non-blocking broadcast; a slow subscriber lags (and is told how many lines it
//! missed) but never holds a logger up.

use std::collections::VecDeque;
use std::fmt::{self, Write as _};
use std::sync::atomic::{AtomicU64, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, OnceLock, PoisonError};
use std::time::{SystemTime, UNIX_EPOCH};

use tokio::sync::broadcast;
use tracing::field::{Field, Visit};
use tracing::{Event, Level, Subscriber};
use tracing_subscriber::Layer;
use tracing_subscriber::layer::Context;

use crate::dto::{LogLevel, LogLine};

/// Default number of lines kept (`logging.ring_size`).
pub const DEFAULT_RING_SIZE: usize = 2000;
/// Capacity of the broadcast channel between the layer and the WebSocket connections.
const BROADCAST_CAPACITY: usize = 1024;
/// Longest message kept per line, in bytes.
const MAX_MESSAGE: usize = 4096;

/// Maps the internal id of a part of a stream that is transcoded inline to its parent
/// stream (AD-75); `None` for every other id.
type ParentOf = Arc<dyn Fn(&str) -> Option<String> + Send + Sync>;

struct Resolver(ParentOf);

impl fmt::Debug for Resolver {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("Resolver")
    }
}

#[derive(Debug)]
struct Inner {
    ring: Mutex<VecDeque<Arc<LogLine>>>,
    capacity: AtomicUsize,
    next_id: AtomicU64,
    tx: broadcast::Sender<Arc<LogLine>>,
    resolver: OnceLock<Resolver>,
}

/// The log ring buffer. Cheap to clone; clones share the buffer.
#[derive(Debug, Clone)]
pub struct LogBuffer {
    inner: Arc<Inner>,
}

impl LogBuffer {
    /// A buffer keeping at most `capacity` lines (at least 1).
    #[must_use]
    pub fn new(capacity: usize) -> Self {
        let capacity = capacity.max(1);
        let (tx, _) = broadcast::channel(BROADCAST_CAPACITY);
        Self {
            inner: Arc::new(Inner {
                ring: Mutex::new(VecDeque::with_capacity(capacity.min(4096))),
                capacity: AtomicUsize::new(capacity),
                next_id: AtomicU64::new(1),
                tx,
                resolver: OnceLock::new(),
            }),
        }
    }

    fn ring(&self) -> MutexGuard<'_, VecDeque<Arc<LogLine>>> {
        self.inner
            .ring
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
    }

    /// Changes the number of lines kept (`logging.ring_size`); older lines are dropped.
    pub fn set_capacity(&self, capacity: usize) {
        let capacity = capacity.max(1);
        self.inner.capacity.store(capacity, Ordering::Relaxed);
        let mut ring = self.ring();
        while ring.len() > capacity {
            ring.pop_front();
        }
    }

    /// Teaches the buffer which stream a part of a stream that is transcoded inline belongs
    /// to (AD-75): a line logged with `stream=tv~sd` (or by the transcoder `tv~transcode`) is
    /// then a line of stream `tv`, and keeps the internal id in `part`. Set once; the engine
    /// and the stdout log keep the internal id, which is the truth.
    pub fn set_parent_of(
        &self,
        parent_of: impl Fn(&str) -> Option<String> + Send + Sync + 'static,
    ) {
        let _ = self.inner.resolver.set(Resolver(Arc::new(parent_of)));
    }

    /// The parent of internal id `id`, when the id is a part of an inline stream.
    fn parent_of(&self, id: &str) -> Option<String> {
        let resolver = self.inner.resolver.get()?;
        (resolver.0)(id).filter(|parent| parent != id)
    }

    /// The `tracing` layer that feeds this buffer.
    #[must_use]
    pub fn layer(&self) -> LogLayer {
        LogLayer {
            buffer: self.clone(),
        }
    }

    /// Adds a line. The id is assigned here.
    pub fn push(
        &self,
        level: LogLevel,
        target: &str,
        stream: Option<String>,
        message: String,
    ) -> Arc<LogLine> {
        let (stream, part) = match stream {
            Some(id) => match self.parent_of(&id) {
                Some(parent) => (Some(parent), Some(id)),
                None => (Some(id), None),
            },
            None => (None, None),
        };
        let line = {
            // The id is assigned under the ring lock so that ring order equals id order; a
            // WebSocket backlog relies on that to avoid duplicates.
            let mut ring = self.ring();
            let line = Arc::new(LogLine {
                id: self.inner.next_id.fetch_add(1, Ordering::Relaxed),
                ts_ms: now_ms(),
                level,
                target: target.to_owned(),
                stream,
                part,
                message,
            });
            let capacity = self.inner.capacity.load(Ordering::Relaxed);
            while ring.len() >= capacity {
                ring.pop_front();
            }
            ring.push_back(Arc::clone(&line));
            line
        };
        // No subscribers is the normal case; the error only says nobody listens.
        let _ = self.inner.tx.send(Arc::clone(&line));
        line
    }

    /// Subscribes to new lines.
    #[must_use]
    pub fn subscribe(&self) -> broadcast::Receiver<Arc<LogLine>> {
        self.inner.tx.subscribe()
    }

    /// The newest lines that match, oldest first, at most `limit`.
    #[must_use]
    pub fn tail(&self, filter: &LogFilter, limit: usize) -> Vec<Arc<LogLine>> {
        let ring = self.ring();
        let mut out: Vec<Arc<LogLine>> = ring
            .iter()
            .rev()
            .filter(|l| filter.matches(l))
            .take(limit)
            .cloned()
            .collect();
        out.reverse();
        out
    }

    /// Number of lines currently kept.
    #[must_use]
    pub fn len(&self) -> usize {
        self.ring().len()
    }

    /// True when no line was logged yet.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.ring().is_empty()
    }
}

/// Which lines [`LogBuffer::tail`] returns.
#[derive(Debug, Clone, Default)]
pub struct LogFilter {
    /// Only lines of this stream.
    pub stream: Option<String>,
    /// Only lines at this level or more severe.
    pub level: Option<LogLevel>,
}

impl LogFilter {
    fn matches(&self, line: &LogLine) -> bool {
        if let Some(level) = self.level
            && line.level > level
        {
            return false;
        }
        match &self.stream {
            // The stream the operator knows, or the internal id of one of its parts.
            Some(stream) => {
                line.stream.as_deref() == Some(stream.as_str())
                    || line.part.as_deref() == Some(stream.as_str())
            }
            None => true,
        }
    }
}

fn now_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| u64::try_from(d.as_millis()).unwrap_or(u64::MAX))
}

/// Turns tracing events into [`LogLine`]s in a [`LogBuffer`].
#[derive(Debug, Clone)]
pub struct LogLayer {
    buffer: LogBuffer,
}

impl<S: Subscriber> Layer<S> for LogLayer {
    fn on_event(&self, event: &Event<'_>, _ctx: Context<'_, S>) {
        let meta = event.metadata();
        let mut visitor = Collect::default();
        event.record(&mut visitor);
        let mut message = visitor.message;
        if !visitor.fields.is_empty() {
            if !message.is_empty() {
                message.push(' ');
            }
            message.push_str(&visitor.fields);
        }
        truncate(&mut message, MAX_MESSAGE);
        // The worker of an inline transcoder logs with `transcoder=<id>`: its lines belong to
        // the stream it transcodes.
        let stream = visitor.stream.or_else(|| {
            visitor
                .transcoder
                .filter(|id| self.buffer.parent_of(id).is_some())
        });
        self.buffer
            .push(level_of(*meta.level()), meta.target(), stream, message);
    }
}

fn level_of(level: Level) -> LogLevel {
    match level {
        Level::ERROR => LogLevel::Error,
        Level::WARN => LogLevel::Warn,
        Level::INFO => LogLevel::Info,
        Level::DEBUG => LogLevel::Debug,
        Level::TRACE => LogLevel::Trace,
    }
}

fn truncate(s: &mut String, max: usize) {
    if s.len() > max {
        let mut cut = max;
        while !s.is_char_boundary(cut) {
            cut -= 1;
        }
        s.truncate(cut);
        s.push('…');
    }
}

/// Collects the message and the other fields of an event.
#[derive(Default)]
struct Collect {
    message: String,
    fields: String,
    stream: Option<String>,
    transcoder: Option<String>,
}

impl Collect {
    fn field(&mut self, name: &str, value: &dyn fmt::Display) {
        if !self.fields.is_empty() {
            self.fields.push(' ');
        }
        // Writing to a String cannot fail.
        let _ = write!(self.fields, "{name}={value}");
    }
}

impl Visit for Collect {
    fn record_str(&mut self, field: &Field, value: &str) {
        match field.name() {
            "message" => value.clone_into(&mut self.message),
            "stream" => self.stream = Some(value.to_owned()),
            "transcoder" => {
                self.transcoder = Some(value.to_owned());
                self.field("transcoder", &value);
            }
            name => self.field(name, &value),
        }
    }

    fn record_debug(&mut self, field: &Field, value: &dyn fmt::Debug) {
        match field.name() {
            "message" => {
                self.message.clear();
                let _ = write!(self.message, "{value:?}");
            }
            "stream" => self.stream = Some(format!("{value:?}")),
            "transcoder" => {
                // `%id` reaches the visitor as debug text of a `Display` wrapper.
                let text = format!("{value:?}");
                self.transcoder = Some(text.clone());
                self.field("transcoder", &text);
            }
            name => {
                let text = format!("{value:?}");
                self.field(name, &text);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use tracing_subscriber::layer::SubscriberExt;

    fn with_buffer<R>(capacity: usize, f: impl FnOnce(&LogBuffer) -> R) -> R {
        let buffer = LogBuffer::new(capacity);
        let subscriber = tracing_subscriber::registry().with(buffer.layer());
        tracing::subscriber::with_default(subscriber, || f(&buffer))
    }

    #[test]
    fn layer_records_message_fields_and_stream() {
        with_buffer(10, |buffer| {
            tracing::info!(stream = "news", bitrate = 42, "input up");
            tracing::warn!("plain");
            let lines = buffer.tail(&LogFilter::default(), 10);
            assert_eq!(lines.len(), 2);
            assert_eq!(lines[0].level, LogLevel::Info);
            assert_eq!(lines[0].stream.as_deref(), Some("news"));
            assert_eq!(lines[0].message, "input up bitrate=42");
            assert_eq!(lines[1].message, "plain");
            assert!(lines[0].id < lines[1].id);
        });
    }

    #[test]
    fn ring_keeps_only_the_newest_lines() {
        with_buffer(3, |buffer| {
            for i in 0..5 {
                tracing::info!("line {i}");
            }
            let lines = buffer.tail(&LogFilter::default(), 100);
            let texts: Vec<&str> = lines.iter().map(|l| l.message.as_str()).collect();
            assert_eq!(texts, ["line 2", "line 3", "line 4"]);
            buffer.set_capacity(1);
            assert_eq!(buffer.len(), 1);
        });
    }

    #[test]
    fn filters_by_level_and_stream() {
        with_buffer(10, |buffer| {
            tracing::debug!(stream = "a", "d");
            tracing::info!(stream = "a", "i");
            tracing::error!(stream = "b", "e");
            let at_info = LogFilter {
                level: Some(LogLevel::Info),
                ..LogFilter::default()
            };
            assert_eq!(buffer.tail(&at_info, 10).len(), 2);
            let only_a = LogFilter {
                stream: Some("a".to_owned()),
                ..LogFilter::default()
            };
            assert_eq!(buffer.tail(&only_a, 10).len(), 2);
            assert_eq!(buffer.tail(&only_a, 1)[0].message, "i");
        });
    }

    #[test]
    fn lines_of_the_parts_of_an_inline_stream_are_lines_of_the_stream() {
        with_buffer(20, |buffer| {
            buffer.set_parent_of(|id| id.strip_prefix("tv~").map(|_| "tv".to_owned()));
            let sd = "tv~sd".to_owned();
            tracing::info!(stream = "tv~source", "input up");
            tracing::info!(stream = %sd, "rendition up");
            tracing::info!(transcoder = "tv~transcode", "transcoder running");
            tracing::info!(transcoder = "ladder", "standalone transcoder");
            tracing::info!(stream = "tv", "the stream itself");
            tracing::info!(stream = "plain", "another stream");
            let lines = buffer.tail(&LogFilter::default(), 20);
            let seen: Vec<(Option<&str>, Option<&str>)> = lines
                .iter()
                .map(|l| (l.stream.as_deref(), l.part.as_deref()))
                .collect();
            assert_eq!(
                seen,
                [
                    (Some("tv"), Some("tv~source")),
                    (Some("tv"), Some("tv~sd")),
                    (Some("tv"), Some("tv~transcode")),
                    // A standalone transcoder is not a part of a stream.
                    (None, None),
                    (Some("tv"), None),
                    (Some("plain"), None),
                ]
            );
            // The internal id stays in the text of a worker line: it is the truth.
            assert_eq!(
                lines[2].message,
                "transcoder running transcoder=tv~transcode"
            );

            // The stream filter finds every line of the stream, and the internal id finds
            // the lines of its part.
            let of = |stream: &str| LogFilter {
                stream: Some(stream.to_owned()),
                ..LogFilter::default()
            };
            assert_eq!(buffer.tail(&of("tv"), 20).len(), 4);
            assert_eq!(buffer.tail(&of("tv~sd"), 20).len(), 1);
            assert_eq!(buffer.tail(&of("plain"), 20).len(), 1);
        });
    }

    #[test]
    fn long_messages_are_cut() {
        let mut s = "é".repeat(MAX_MESSAGE);
        truncate(&mut s, MAX_MESSAGE);
        assert!(s.len() <= MAX_MESSAGE + '…'.len_utf8());
        assert!(s.ends_with('…'));
    }
}
