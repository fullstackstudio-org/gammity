//! Process-wide datapath tunables (`settings.udp_flush_ms`, `settings.net`).
//!
//! The UDP flush window trades a few milliseconds of latency for far fewer wake-ups and
//! system calls: datagrams are collected for a short window and then sent as one batch. It
//! is a plain atomic, read on every batch, so a config reload changes it for running outputs
//! without a restart. `0` turns the window off.

use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};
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

static NET_TXTIME: AtomicBool = AtomicBool::new(false);
static NET_BUSY_POLL_US: AtomicU32 = AtomicU32::new(0);

/// Sets `settings.net.txtime`: CBR UDP outputs opened from now on try kernel pacing
/// (`SO_TXTIME` with an `fq`/`etf` qdisc). Running outputs keep their mode.
pub fn set_net_txtime(on: bool) {
    NET_TXTIME.store(on, Ordering::Relaxed);
}

/// Whether CBR UDP outputs should try kernel pacing (`settings.net.txtime`).
pub fn net_txtime() -> bool {
    NET_TXTIME.load(Ordering::Relaxed)
}

/// Sets `settings.net.busy_poll_us`: `SO_BUSY_POLL` for UDP input sockets opened from now on.
pub fn set_net_busy_poll_us(us: u32) {
    NET_BUSY_POLL_US.store(us, Ordering::Relaxed);
}

/// `SO_BUSY_POLL` in microseconds for new UDP input sockets; zero leaves it off.
pub fn net_busy_poll_us() -> u32 {
    NET_BUSY_POLL_US.load(Ordering::Relaxed)
}
