//! A cap on the open connections of a listener (used by the peer listeners: `/cluster/v1/`
//! and, later, `/link/v1/`).
//!
//! A connection takes a permit when it is accepted and gives it back when it closes. When
//! every permit is taken, a new connection is closed at once instead of being served, so a
//! flood of connections cannot exhaust file descriptors or memory, and legitimate peers simply
//! retry on their next poll.

use std::io;
use std::pin::Pin;
use std::sync::Arc;
use std::task::{Context, Poll};
use std::time::{Duration, Instant};

use axum::serve::Listener;
use tokio::io::{AsyncRead, AsyncWrite, ReadBuf};
use tokio::sync::{OwnedSemaphorePermit, Semaphore};

/// A connection with its permit (none on listeners without a cap).
#[derive(Debug)]
pub struct Permitted<T> {
    inner: T,
    _permit: Option<OwnedSemaphorePermit>,
}

impl<T> Permitted<T> {
    /// `inner` holding `permit` for as long as it lives.
    pub(crate) fn new(inner: T, permit: Option<OwnedSemaphorePermit>) -> Self {
        Self {
            inner,
            _permit: permit,
        }
    }

    /// The connection.
    pub(crate) fn get_ref(&self) -> &T {
        &self.inner
    }
}

impl<T: AsyncRead + Unpin> AsyncRead for Permitted<T> {
    fn poll_read(
        mut self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        buf: &mut ReadBuf<'_>,
    ) -> Poll<io::Result<()>> {
        Pin::new(&mut self.inner).poll_read(cx, buf)
    }
}

impl<T: AsyncWrite + Unpin> AsyncWrite for Permitted<T> {
    fn poll_write(
        mut self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        buf: &[u8],
    ) -> Poll<io::Result<usize>> {
        Pin::new(&mut self.inner).poll_write(cx, buf)
    }

    fn poll_flush(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        Pin::new(&mut self.inner).poll_flush(cx)
    }

    fn poll_shutdown(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        Pin::new(&mut self.inner).poll_shutdown(cx)
    }

    fn poll_write_vectored(
        mut self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        bufs: &[io::IoSlice<'_>],
    ) -> Poll<io::Result<usize>> {
        Pin::new(&mut self.inner).poll_write_vectored(cx, bufs)
    }

    fn is_write_vectored(&self) -> bool {
        self.inner.is_write_vectored()
    }
}

/// The permits of one listener; `None` means no cap.
#[derive(Debug, Clone)]
pub(crate) struct Cap {
    permits: Option<Arc<Semaphore>>,
    last_log: Arc<std::sync::Mutex<Option<Instant>>>,
}

/// A full listener is logged at most this often.
const FULL_LOG_EVERY: Duration = Duration::from_secs(60);

impl Cap {
    pub(crate) fn new(max: Option<usize>) -> Self {
        Self {
            permits: max.map(|n| Arc::new(Semaphore::new(n.max(1)))),
            last_log: Arc::default(),
        }
    }

    /// A permit for a new connection: `Ok(None)` without a cap, `Err` when the cap is
    /// reached (the caller closes the connection).
    pub(crate) fn admit(&self) -> Result<Option<OwnedSemaphorePermit>, ()> {
        let Some(sem) = &self.permits else {
            return Ok(None);
        };
        match Arc::clone(sem).try_acquire_owned() {
            Ok(p) => Ok(Some(p)),
            Err(_) => {
                let mut last = self
                    .last_log
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner);
                if last.is_none_or(|t| t.elapsed() >= FULL_LOG_EVERY) {
                    *last = Some(Instant::now());
                    tracing::warn!(
                        "a peer listener reached its connection limit: new connections are closed"
                    );
                }
                Err(())
            }
        }
    }
}

/// A plain listener whose connections hold a permit of a [`Cap`].
pub(crate) struct Limited<L> {
    inner: L,
    cap: Cap,
}

impl<L> Limited<L> {
    pub(crate) fn new(inner: L, cap: Cap) -> Self {
        Self { inner, cap }
    }
}

impl<L> Listener for Limited<L>
where
    L: Listener,
    L::Io: Unpin,
{
    type Io = Permitted<L::Io>;
    type Addr = L::Addr;

    async fn accept(&mut self) -> (Self::Io, Self::Addr) {
        loop {
            let (io, addr) = self.inner.accept().await;
            if let Ok(permit) = self.cap.admit() {
                return (Permitted::new(io, permit), addr);
            }
            // Over the cap: dropping `io` closes the connection.
        }
    }

    fn local_addr(&self) -> io::Result<Self::Addr> {
        self.inner.local_addr()
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use super::*;

    #[test]
    fn the_cap_admits_up_to_its_size_and_frees_on_drop() {
        let cap = Cap::new(Some(2));
        let a = cap.admit().unwrap();
        let b = cap.admit().unwrap();
        assert!(a.is_some() && b.is_some());
        assert!(cap.admit().is_err());
        drop(a);
        assert!(cap.admit().unwrap().is_some());
        assert!(Cap::new(None).admit().unwrap().is_none());
    }
}
