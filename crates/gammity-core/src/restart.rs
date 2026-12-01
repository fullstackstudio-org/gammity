//! Restart policy with exponential backoff and a small handle for cancellable tasks.

use std::time::Duration;

use tokio::task::JoinHandle;
use tokio_util::sync::CancellationToken;

/// Default time a task gets to stop after cancellation before it is aborted.
pub const STOP_TIMEOUT: Duration = Duration::from_secs(1);

/// Exponential backoff for restarting failed tasks: `initial`, doubling, capped at `max`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct RestartPolicy {
    /// First delay after a failure.
    pub initial: Duration,
    /// Upper bound of the delay.
    pub max: Duration,
    /// A run that lasted at least this long resets the delay to `initial`.
    pub reset_after: Duration,
}

impl Default for RestartPolicy {
    /// 1 s, doubling up to 30 s; reset after 30 s of healthy running.
    fn default() -> Self {
        Self {
            initial: Duration::from_secs(1),
            max: Duration::from_secs(30),
            reset_after: Duration::from_secs(30),
        }
    }
}

/// Backoff state for one restarting task.
#[derive(Debug, Clone)]
pub struct Backoff {
    policy: RestartPolicy,
    next: Duration,
}

impl Backoff {
    /// Starts at `policy.initial`.
    pub fn new(policy: RestartPolicy) -> Self {
        Self {
            policy,
            next: policy.initial,
        }
    }

    /// Delay before the next restart, given how long the failed run lasted.
    pub fn next_delay(&mut self, ran_for: Duration) -> Duration {
        if ran_for >= self.policy.reset_after {
            self.next = self.policy.initial;
        }
        let delay = self.next.min(self.policy.max);
        self.next = (self.next.saturating_mul(2)).min(self.policy.max);
        delay
    }
}

/// How a supervised attempt ended.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum Exit {
    /// Returned normally.
    Ok,
    /// Returned an error.
    Failed(String),
    /// Panicked (or was aborted).
    Panicked(String),
}

/// Classifies the join result of a spawned attempt.
pub(crate) fn classify<E: std::fmt::Display>(
    result: Result<Result<(), E>, tokio::task::JoinError>,
) -> Exit {
    match result {
        Ok(Ok(())) => Exit::Ok,
        Ok(Err(e)) => Exit::Failed(e.to_string()),
        Err(e) if e.is_panic() => {
            let payload = e.into_panic();
            let msg = payload
                .downcast_ref::<&str>()
                .map(|s| (*s).to_owned())
                .or_else(|| payload.downcast_ref::<String>().cloned())
                .unwrap_or_else(|| "panic".to_owned());
            Exit::Panicked(msg)
        }
        Err(_) => Exit::Panicked("task aborted".to_owned()),
    }
}

/// A spawned task together with the token that stops it.
#[derive(Debug)]
pub(crate) struct TaskHandle {
    pub(crate) cancel: CancellationToken,
    pub(crate) join: JoinHandle<()>,
}

impl TaskHandle {
    /// Cancels the task and waits up to `timeout`; aborts it if it does not stop in time.
    /// Returns true when it stopped gracefully.
    pub(crate) async fn stop(self, timeout: Duration) -> bool {
        let TaskHandle { cancel, mut join } = self;
        cancel.cancel();
        match tokio::time::timeout(timeout, &mut join).await {
            Ok(_) => true,
            Err(_) => {
                tracing::warn!("task did not stop within {timeout:?}, aborting");
                join.abort();
                // An aborted task completes at its next yield point.
                let _ = join.await;
                false
            }
        }
    }
}

/// Stops many tasks at once: cancels them all, then waits for them against one deadline
/// (1.5 x `timeout` from now) and aborts those that did not stop by then. The whole call takes
/// at most about that however many tasks there are (task 15.7: a node whose fence ended
/// stops every stream of its exclusive jobs within one stop timeout, not one per task).
pub(crate) async fn stop_all(handles: Vec<TaskHandle>, timeout: Duration) {
    for h in &handles {
        h.cancel.cancel();
    }
    // A runner task stops its own attempt within `timeout` (it aborts it then): half a
    // timeout more lets it do that before it is aborted itself, so no attempt is orphaned.
    let deadline = tokio::time::Instant::now() + timeout + timeout / 2;
    let mut late = 0usize;
    for TaskHandle { mut join, .. } in handles {
        if tokio::time::timeout_at(deadline, &mut join).await.is_err() {
            late += 1;
            join.abort();
            // An aborted task completes at its next yield point.
            let _ = join.await;
        }
    }
    if late > 0 {
        tracing::warn!(
            tasks = late,
            "tasks did not stop within {timeout:?}, aborted"
        );
    }
}

/// Sleeps for `delay` unless `cancel` fires first. Returns false when cancelled.
pub(crate) async fn sleep_or_cancel(delay: Duration, cancel: &CancellationToken) -> bool {
    tokio::select! {
        _ = cancel.cancelled() => false,
        _ = tokio::time::sleep(delay) => true,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn backoff_doubles_caps_and_resets() {
        let mut b = Backoff::new(RestartPolicy::default());
        let quick = Duration::from_millis(10);
        let delays: Vec<u64> = (0..7).map(|_| b.next_delay(quick).as_secs()).collect();
        assert_eq!(delays, vec![1, 2, 4, 8, 16, 30, 30]);
        assert_eq!(
            b.next_delay(Duration::from_secs(31)),
            Duration::from_secs(1)
        );
        assert_eq!(b.next_delay(quick), Duration::from_secs(2));
    }
}
