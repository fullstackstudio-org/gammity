//! Raises the soft `RLIMIT_NOFILE` to the hard limit at start.
//!
//! Every SRT caller, UDP input, HTTP client and file needs a descriptor. A manual run from a
//! shell usually has a soft limit of 1024 and hits `EMFILE` with many callers; the systemd unit
//! already sets `LimitNOFILE`. The hard limit is what the process may take for itself, so
//! gammity does that on its own.
//!
//! The raise happens first thing in `main`, before the logger exists, so the outcome is kept
//! and logged by [`log_when_ready`] as soon as the logger is installed.

use std::sync::OnceLock;
use std::time::Duration;

use rustix::process::{Resource, Rlimit, getrlimit, setrlimit};

/// The ceiling macOS accepts for a soft limit (`OPEN_MAX`); raising to `RLIM_INFINITY` fails
/// there with `EINVAL`.
#[cfg(not(target_os = "linux"))]
const PLATFORM_CAP: u64 = 10_240;

/// What the raise did.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Outcome {
    /// The soft limit was raised from `from` to `to`.
    Raised { from: u64, to: u64 },
    /// The soft limit was already at the most this process may use.
    Unchanged { limit: u64 },
    /// Reading or setting the limit failed.
    Failed { soft: Option<u64>, error: String },
}

static OUTCOME: OnceLock<Outcome> = OnceLock::new();

/// The soft limit to ask for, or `None` when there is nothing to raise.
///
/// `hard` is `None` for an unlimited hard limit. `ceiling` is what the OS accepts for a soft
/// limit (`fs.nr_open` on Linux, `OPEN_MAX` on macOS); the target never exceeds it.
#[must_use]
pub fn target(soft: Option<u64>, hard: Option<u64>, ceiling: u64) -> Option<u64> {
    let want = hard.map_or(ceiling, |h| h.min(ceiling));
    match soft {
        // An unlimited soft limit cannot be raised further.
        None => None,
        Some(s) if s >= want => None,
        Some(_) => Some(want),
    }
}

/// What the kernel accepts as a soft limit.
fn ceiling() -> u64 {
    #[cfg(target_os = "linux")]
    {
        // A soft limit above `fs.nr_open` is refused with EPERM, also for an unlimited hard limit.
        std::fs::read_to_string("/proc/sys/fs/nr_open")
            .ok()
            .and_then(|s| s.trim().parse().ok())
            .unwrap_or(1_048_576)
    }
    #[cfg(not(target_os = "linux"))]
    {
        PLATFORM_CAP
    }
}

/// Raises the soft limit; safe to call more than once (later calls return the first outcome).
pub fn raise() -> &'static Outcome {
    OUTCOME.get_or_init(|| {
        let current = getrlimit(Resource::Nofile);
        let soft = current.current;
        match target(soft, current.maximum, ceiling()) {
            None => Outcome::Unchanged {
                limit: soft.unwrap_or(u64::MAX),
            },
            Some(to) => {
                let new = Rlimit {
                    current: Some(to),
                    maximum: current.maximum,
                };
                match setrlimit(Resource::Nofile, new) {
                    Ok(()) => Outcome::Raised {
                        from: soft.unwrap_or(u64::MAX),
                        to,
                    },
                    Err(e) => Outcome::Failed {
                        soft,
                        error: e.to_string(),
                    },
                }
            }
        }
    })
}

/// Logs the outcome of [`raise`]: one info line, or a warning when raising failed.
pub fn log(outcome: &Outcome) {
    match outcome {
        Outcome::Raised { from, to } => {
            tracing::info!(from, to, "raised the open files limit (RLIMIT_NOFILE)");
        }
        Outcome::Unchanged { limit } => {
            tracing::info!(
                limit,
                "open files limit (RLIMIT_NOFILE) is already at its maximum"
            );
        }
        Outcome::Failed { soft, error } => {
            tracing::warn!(
                soft = soft.map_or_else(|| "unlimited".to_owned(), |s| s.to_string()),
                %error,
                "cannot raise the open files limit (RLIMIT_NOFILE); many streams may hit 'too many open files'"
            );
        }
    }
}

/// Logs `outcome` once the global logger is installed (it is built later, inside `run`).
///
/// A short-lived helper thread waits for the subscriber and then logs; if none shows up
/// within a minute the line is dropped. Spawn it after the single-threaded environment setup
/// in `main`.
pub fn log_when_ready(outcome: &'static Outcome) {
    let spawned = std::thread::Builder::new()
        .name("rlimit-log".into())
        .spawn(move || {
            for _ in 0..6000 {
                if tracing::dispatcher::has_been_set() {
                    log(outcome);
                    return;
                }
                std::thread::sleep(Duration::from_millis(10));
            }
        });
    // A failed spawn only loses the log line.
    drop(spawned);
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn raises_to_the_hard_limit() {
        assert_eq!(target(Some(1024), Some(524_288), 1_048_576), Some(524_288));
    }

    #[test]
    fn unlimited_hard_limit_is_capped_at_the_ceiling() {
        assert_eq!(target(Some(256), None, 10_240), Some(10_240));
    }

    #[test]
    fn hard_limit_above_the_ceiling_is_capped() {
        assert_eq!(
            target(Some(1024), Some(u64::MAX), 1_048_576),
            Some(1_048_576)
        );
    }

    #[test]
    fn nothing_to_raise_when_soft_is_already_at_the_target() {
        assert_eq!(target(Some(4096), Some(4096), 1_048_576), None);
        assert_eq!(target(Some(1_048_576), None, 1_048_576), None);
        assert_eq!(target(None, Some(4096), 1_048_576), None);
    }

    #[test]
    fn raise_never_lowers_and_is_idempotent() {
        let before = getrlimit(Resource::Nofile).current;
        let first = raise().clone();
        let after = getrlimit(Resource::Nofile).current;
        if let (Some(b), Some(a)) = (before, after) {
            assert!(a >= b, "{first:?}: soft limit went from {b} to {a}");
        }
        assert_eq!(&first, raise());
    }
}
