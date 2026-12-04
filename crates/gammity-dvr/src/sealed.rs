//! Notification of sealed extents: the hand-off from the DVR I/O threads to whoever wants to
//! know that a recording unit is finished and immutable (the `record.done` hook).
//!
//! The I/O threads never wait for the receiver: a full channel drops the notification and
//! counts it ([`SealedHub::dropped`]). Notifications are built lazily, so an engine without a
//! subscriber does no extra work (not even reading the checksum).

use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Mutex, PoisonError};

use tokio::sync::mpsc::error::TrySendError;
use tokio::sync::mpsc::{Receiver, Sender, channel};

/// One extent the recorder has sealed. A sealed extent never changes again.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SealedExtent {
    /// The archive (the stream id; an inline part records into the archive of its parent).
    pub archive: String,
    /// The data file, relative to the DVR root (`<archive>/<YYYY-MM-DD>/<HHMMSS>.ts`).
    pub path: String,
    /// Start of the first segment, Unix ms.
    pub from_ms: i64,
    /// End of the last segment, Unix ms.
    pub to_ms: i64,
    /// Length of the data file in bytes.
    pub bytes: u64,
    /// SHA-256 of the data file, lowercase hex (read back from the `.sum` sidecar).
    pub sha256: String,
}

/// Where the sealed extents of a manager are announced. At most one subscriber; a new
/// subscription replaces the old one.
#[derive(Debug, Default)]
pub struct SealedHub {
    tx: Mutex<Option<Sender<SealedExtent>>>,
    dropped: AtomicU64,
}

impl SealedHub {
    /// Subscribes with a channel of `capacity` notifications (at least 1).
    pub fn subscribe(&self, capacity: usize) -> Receiver<SealedExtent> {
        let (tx, rx) = channel(capacity.max(1));
        self.connect(tx);
        rx
    }

    /// Delivers to `tx` from now on, replacing the previous subscriber.
    pub fn connect(&self, tx: Sender<SealedExtent>) {
        *self.tx.lock().unwrap_or_else(PoisonError::into_inner) = Some(tx);
    }

    /// Notifications dropped because the channel was full.
    #[must_use]
    pub fn dropped(&self) -> u64 {
        self.dropped.load(Ordering::Relaxed)
    }

    /// Whether anyone listens.
    pub(crate) fn wanted(&self) -> bool {
        self.tx
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .as_ref()
            .is_some_and(|tx| !tx.is_closed())
    }

    /// Hands `event` over without waiting.
    pub(crate) fn publish(&self, event: SealedExtent) {
        let mut guard = self.tx.lock().unwrap_or_else(PoisonError::into_inner);
        let Some(tx) = guard.as_ref() else { return };
        match tx.try_send(event) {
            Ok(()) => {}
            Err(TrySendError::Full(_)) => {
                self.dropped.fetch_add(1, Ordering::Relaxed);
            }
            Err(TrySendError::Closed(_)) => *guard = None,
        }
    }
}
