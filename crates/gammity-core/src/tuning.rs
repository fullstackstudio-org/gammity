//! Process-wide datapath tunables that apply live (`settings.udp_flush_ms`).
//!
//! The UDP flush window trades a few milliseconds of latency for far fewer wake-ups and
//! system calls: datagrams are collected for a short window and then sent as one batch. It
//! is a plain atomic, read on every batch, so a config reload changes it for running outputs
//! without a restart. `0` turns the window off.

use std::sync::atomic::{AtomicU32, Ordering};
use std::time::Duration;

/// Default of `settings.udp_flush_ms`.
pub const DEFAULT_UDP_FLUSH_MS: u32 = 4;

static UDP_FLUSH_MS: AtomicU32 = AtomicU32::new(DEFAULT_UDP_FLUSH_MS);

/// Sets how long a UDP output (without CBR) may hold datagrams to send them in one batch.
pub fn set_udp_flush_ms(ms: u32) {
    UDP_FLUSH_MS.store(ms, Ordering::Relaxed);
}

/// How long a UDP output (without CBR) may hold datagrams; zero sends at once.
pub fn udp_flush() -> Duration {
    Duration::from_millis(u64::from(UDP_FLUSH_MS.load(Ordering::Relaxed)))
}
