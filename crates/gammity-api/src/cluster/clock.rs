//! The clock of the controller election (task 15.2).
//!
//! A holder counts its validity in local milliseconds, so its clock must keep running while
//! the machine is suspended: a clock that stops would let a resumed holder believe in a
//! validity that ended long ago, while the others elected a new controller. `std`'s
//! `Instant` does not qualify: on Linux it is `CLOCK_MONOTONIC`, which stops during system
//! suspend (and, with some hypervisors, while a VM is paused).
//!
//! - Linux (the target): `CLOCK_BOOTTIME`, which also counts the time spent in suspend.
//! - macOS (development only): `CLOCK_MONOTONIC`, which on macOS is based on
//!   `mach_continuous_time` and keeps running during sleep (unlike `Instant`, which uses
//!   `CLOCK_UPTIME_RAW` there).
//! - Elsewhere: `CLOCK_MONOTONIC`; such builds are not supported for clusters.
//!
//! What no clock can detect is a VM that is frozen and resumed by a hypervisor that hides
//! the pause from the guest (the guest's boot time does not advance either). Such pauses
//! must stay well below a lease, or the node must not be a candidate; see `docs/cluster.md`.

use rustix::time::{ClockId, clock_gettime};

#[cfg(any(target_os = "linux", target_os = "android"))]
const CLOCK: ClockId = ClockId::Boottime;

#[cfg(not(any(target_os = "linux", target_os = "android")))]
const CLOCK: ClockId = ClockId::Monotonic;

/// Milliseconds on the election clock since an arbitrary point (boot, usually). Never goes
/// back; keeps running during suspend where the platform allows it (see the module docs).
#[must_use]
pub fn now_ms() -> u64 {
    let t = clock_gettime(CLOCK);
    let secs = u64::try_from(t.tv_sec).unwrap_or(0);
    let millis = u64::try_from(t.tv_nsec).unwrap_or(0) / 1_000_000;
    secs.saturating_mul(1000).saturating_add(millis)
}

/// Microseconds on the same clock as [`now_ms`]: the clock of cluster alignment, whose
/// exchanges carry it in both directions so the decider can fit the offset of every member
/// (see `align::clockfit`). The wall clock plays no part in alignment.
///
/// With the cargo feature `test-faults` it is shifted by [`CLUSTER_CLOCK_OFFSET_ENV`]
/// (milliseconds, may be negative), so the integration tests can give nodes different clocks.
#[must_use]
pub fn now_us() -> i64 {
    let t = clock_gettime(CLOCK);
    let us = t
        .tv_sec
        .saturating_mul(1_000_000)
        .saturating_add(t.tv_nsec / 1000);
    #[cfg(feature = "test-faults")]
    let us = us.saturating_add(test_offset_ms().saturating_mul(1000));
    us
}

/// Environment variable of the test-only offset of [`now_us`] (milliseconds, may be
/// negative). A release build has no such code.
pub const CLUSTER_CLOCK_OFFSET_ENV: &str = "GAMMITY_TEST_CLUSTER_CLOCK_OFFSET_MS";

#[cfg(feature = "test-faults")]
fn test_offset_ms() -> i64 {
    static OFFSET: std::sync::OnceLock<i64> = std::sync::OnceLock::new();
    *OFFSET.get_or_init(|| {
        std::env::var(CLUSTER_CLOCK_OFFSET_ENV)
            .ok()
            .and_then(|v| v.parse().ok())
            .unwrap_or(0)
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_clock_runs_forward() {
        let a = now_ms();
        std::thread::sleep(std::time::Duration::from_millis(20));
        let b = now_ms();
        assert!(b >= a + 20, "{a} -> {b}");
        assert!(b < a + 5_000, "{a} -> {b}");
    }

    #[test]
    fn the_microsecond_clock_agrees_with_the_millisecond_clock() {
        let a = now_ms();
        let us = now_us();
        let b = now_ms();
        #[cfg(not(feature = "test-faults"))]
        {
            let ms = u64::try_from(us / 1000).unwrap();
            assert!(a <= ms && ms <= b, "{a} <= {ms} <= {b}");
        }
        let _ = (a, us, b);
    }

    /// On Linux the election clock is `CLOCK_BOOTTIME`: it is never behind
    /// `CLOCK_MONOTONIC` (it is ahead by the time spent in suspend).
    #[cfg(target_os = "linux")]
    #[test]
    fn linux_uses_boottime() {
        let mono = clock_gettime(ClockId::Monotonic);
        let boot = now_ms();
        let mono_ms = u64::try_from(mono.tv_sec).unwrap_or(0) * 1000
            + u64::try_from(mono.tv_nsec).unwrap_or(0) / 1_000_000;
        assert!(boot + 1 >= mono_ms, "boottime {boot} < monotonic {mono_ms}");
        assert!(matches!(CLOCK, ClockId::Boottime));
    }
}
