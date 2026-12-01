//! Fixed-window bitrate measurement.

use std::time::Duration;

use tokio::time::Instant;

/// Default measurement window.
pub const DEFAULT_WINDOW: Duration = Duration::from_secs(1);

/// Counts bytes over a fixed window and turns them into bits per second when it rolls over.
#[derive(Debug, Clone)]
pub struct BitrateWindow {
    window: Duration,
    start: Option<Instant>,
    bytes: u64,
}

impl BitrateWindow {
    /// Creates a window of `window` (at least 1 ms).
    pub fn new(window: Duration) -> Self {
        Self {
            window: window.max(Duration::from_millis(1)),
            start: None,
            bytes: 0,
        }
    }

    /// Adds `bytes` to the current window.
    #[inline]
    pub fn add(&mut self, bytes: u64) {
        self.bytes += bytes;
    }

    /// Bytes counted in the current (open) window.
    pub fn bytes(&self) -> u64 {
        self.bytes
    }

    /// When the open window is due to close (`None` before the first packet or roll).
    pub fn due(&self) -> Option<Instant> {
        self.start.map(|s| s + self.window)
    }

    /// Closes the window when it is due. Returns the elapsed time of the closed window and
    /// the bytes it held; the next window starts at `now`.
    pub fn roll(&mut self, now: Instant) -> Option<(Duration, u64)> {
        let start = *self.start.get_or_insert(now);
        let elapsed = now.saturating_duration_since(start);
        if elapsed < self.window {
            return None;
        }
        let bytes = std::mem::take(&mut self.bytes);
        self.start = Some(now);
        Some((elapsed, bytes))
    }
}

/// Bits per second for `bytes` over `elapsed`.
pub fn bps(bytes: u64, elapsed: Duration) -> u64 {
    let ns = elapsed.as_nanos().max(1);
    u64::try_from(u128::from(bytes) * 8 * 1_000_000_000 / ns).unwrap_or(u64::MAX)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rolls_once_per_window() {
        let t0 = Instant::now();
        let mut w = BitrateWindow::new(DEFAULT_WINDOW);
        assert_eq!(w.roll(t0), None);
        w.add(125_000);
        assert_eq!(w.roll(t0 + Duration::from_millis(500)), None);
        let (elapsed, bytes) = w.roll(t0 + Duration::from_secs(1)).expect("due");
        assert_eq!(bps(bytes, elapsed), 1_000_000);
        assert_eq!(w.bytes(), 0);
    }
}
