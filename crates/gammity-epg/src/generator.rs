//! The EIT generator task of one stream.
//!
//! [`EitGenerator::spawn`] follows one channel of the [`EpgStore`] and keeps the stream's
//! [`LiveEit`] up to date, outside the packet path. It builds the tables again
//!
//! - when the channel's data changes (a source refresh),
//! - when the target changes (another source or channel, other settings: a hot reload of the
//!   stream's `epg` section reaches the task through [`EitGenerator::update`]; the stream keeps
//!   running),
//! - at the next programme boundary (present/following moves on) and at segment boundaries
//!   (the schedule drops the past segment); see [`schedule::build`],
//! - and at least once a minute, so a jump of the wall clock is followed.
//!
//! Time comes from a [`Clock`]; tests use a clock on tokio's (paused) timer.

use std::fmt;
use std::sync::Arc;
use std::time::Duration;

use gammity_core::stream::stages::LiveEit;
use tokio::sync::watch;
use tokio_util::sync::CancellationToken;
use tokio_util::task::TaskTracker;

use crate::schedule::{self, EitSettings};
use crate::store::EpgStore;

/// Longest time between two builds.
const MAX_WAIT: Duration = Duration::from_secs(60);

/// Wall-clock time in milliseconds since the Unix epoch.
pub trait Clock: Send + Sync + fmt::Debug + 'static {
    /// The current time.
    fn now_ms(&self) -> i64;
}

/// The system clock.
#[derive(Debug, Clone, Copy, Default)]
pub struct SystemClock;

impl Clock for SystemClock {
    fn now_ms(&self) -> i64 {
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map_or(0, |d| i64::try_from(d.as_millis()).unwrap_or(i64::MAX))
    }
}

/// What a generator follows and how it builds.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct EitTarget {
    /// EPG source id.
    pub source: String,
    /// Channel id in the source (after the id maps).
    pub channel: String,
    /// What the EIT contains.
    pub settings: EitSettings,
}

/// Handle of a running generator task. Dropping it does not stop the task; call
/// [`EitGenerator::stop`].
#[derive(Debug)]
pub struct EitGenerator {
    target: watch::Sender<EitTarget>,
    output: LiveEit,
    cancel: CancellationToken,
}

impl EitGenerator {
    /// Starts a generator for `target` that writes into `output`. The first feed is built
    /// before this returns, so a stream sends valid (possibly empty) present/following from
    /// its first table on.
    pub fn spawn(
        store: EpgStore,
        target: EitTarget,
        output: LiveEit,
        clock: Arc<dyn Clock>,
        tracker: &TaskTracker,
        cancel: CancellationToken,
    ) -> Self {
        let channel = store.watch(&target.source, &target.channel);
        let first = channel.borrow().clone();
        let built = schedule::build(
            first.as_deref(),
            &target.settings,
            clock.now_ms().div_euclid(1000),
        );
        output.set(built.feed);
        let (tx, rx) = watch::channel(target);
        tracker.spawn(run(
            store,
            rx,
            channel,
            output.clone(),
            clock,
            cancel.clone(),
        ));
        Self {
            target: tx,
            output,
            cancel,
        }
    }

    /// Points the generator at a new target (no-op when it is the same).
    pub fn update(&self, target: EitTarget) {
        self.target.send_if_modified(|t| {
            if *t == target {
                return false;
            }
            *t = target;
            true
        });
    }

    /// The handle the generator writes into.
    pub fn output(&self) -> &LiveEit {
        &self.output
    }

    /// Stops the task. The last feed stays in the handle.
    pub fn stop(&self) {
        self.cancel.cancel();
    }
}

async fn run(
    store: EpgStore,
    mut targets: watch::Receiver<EitTarget>,
    mut channel: crate::store::ChannelWatch,
    output: LiveEit,
    clock: Arc<dyn Clock>,
    cancel: CancellationToken,
) {
    let mut target = targets.borrow_and_update().clone();
    loop {
        let now_ms = clock.now_ms();
        let snapshot = channel.borrow_and_update().clone();
        let built = schedule::build(
            snapshot.as_deref(),
            &target.settings,
            now_ms.div_euclid(1000),
        );
        output.set(built.feed);
        let wait = built
            .next_change
            .and_then(|t| u64::try_from(t.saturating_mul(1000).saturating_sub(now_ms)).ok())
            .map_or(MAX_WAIT, Duration::from_millis)
            .min(MAX_WAIT);
        tokio::select! {
            () = cancel.cancelled() => return,
            changed = targets.changed() => {
                if changed.is_err() {
                    return;
                }
                let new = targets.borrow_and_update().clone();
                if new.source != target.source || new.channel != target.channel {
                    channel = store.watch(&new.source, &new.channel);
                }
                target = new;
            }
            changed = channel.changed() => {
                if changed.is_err() {
                    // The store dropped the channel's sender; follow it again.
                    channel = store.watch(&target.source, &target.channel);
                }
            }
            () = tokio::time::sleep(wait) => {}
        }
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use std::collections::HashMap;

    use gammity_config::model::EpgSourceType;
    use gammity_ts::descriptor::Language;
    use gammity_ts::text::Charset;
    use gammity_ts::{Eit, EitEvent};

    use super::*;
    use crate::eit::TextSettings;
    use crate::model::{Channel, LangText, Programme};
    use crate::store::{SourceData, SourceInfo};
    use crate::xmltv::Parsed;

    /// Wall clock on tokio's timer: `base_ms` at creation, then moving with (paused) time.
    #[derive(Debug)]
    struct TestClock {
        base_ms: i64,
        start: tokio::time::Instant,
    }

    impl Clock for TestClock {
        fn now_ms(&self) -> i64 {
            self.base_ms + i64::try_from(self.start.elapsed().as_millis()).unwrap()
        }
    }

    // 2025-11-28 00:00:00 UTC.
    const DAY: i64 = 1_764_288_000;

    fn programme(start: i64, stop: i64, title: &str) -> Programme {
        Programme {
            channel: Arc::from("ch"),
            start,
            stop,
            titles: vec![LangText {
                lang: None,
                text: title.into(),
            }]
            .into(),
            sub_titles: Box::default(),
            descs: Box::default(),
            categories: Box::default(),
            rating: None,
            episode_nums: Box::default(),
        }
    }

    fn data(programmes: Vec<Programme>) -> SourceData {
        let id: Arc<str> = Arc::from("ch");
        SourceData::from_parsed(Parsed {
            channels: vec![Channel::bare(Arc::clone(&id))],
            programmes: HashMap::from([(id, programmes)]),
            ..Parsed::default()
        })
    }

    fn target() -> EitTarget {
        EitTarget {
            source: "src".into(),
            channel: "ch".into(),
            settings: EitSettings {
                text: TextSettings {
                    language: Language(*b"eng"),
                    charset: Charset::Utf8,
                },
                present_following: true,
                schedule: false,
                schedule_days: 1,
                max_bitrate_bps: 100_000,
            },
        }
    }

    /// The title of the present event in the current feed.
    fn present(live: &LiveEit) -> Option<String> {
        let feed = live.get();
        let section = &feed.tables.first()?.parts[0].sections[0];
        let eit = Eit::parse(section).unwrap();
        eit.events
            .first()
            .map(|e: &EitEvent| e.short_event().unwrap().event_name.decode())
    }

    fn store_with(programmes: Vec<Programme>) -> EpgStore {
        let store = EpgStore::new();
        store.register(SourceInfo {
            id: "src".to_owned(),
            kind: EpgSourceType::Xmltv,
            location: "/x".to_owned(),
            refresh_s: 600,
        });
        store.publish("src", data(programmes), Vec::new(), DAY);
        store
    }

    #[tokio::test(start_paused = true)]
    async fn switches_present_following_at_the_event_boundary() {
        let boundary = DAY + 600;
        let store = store_with(vec![
            programme(DAY, boundary, "First"),
            programme(boundary, boundary + 600, "Second"),
        ]);
        let clock = Arc::new(TestClock {
            base_ms: (boundary - 5) * 1000,
            start: tokio::time::Instant::now(),
        });
        let tracker = TaskTracker::new();
        let live = LiveEit::new();
        let g = EitGenerator::spawn(
            store,
            target(),
            live.clone(),
            clock,
            &tracker,
            CancellationToken::new(),
        );
        assert_eq!(present(&live).as_deref(), Some("First"));
        tokio::time::sleep(Duration::from_millis(4_900)).await;
        assert_eq!(present(&live).as_deref(), Some("First"));
        // The task wakes up at the boundary itself; well within the 2 s requirement.
        tokio::time::sleep(Duration::from_millis(150)).await;
        assert_eq!(present(&live).as_deref(), Some("Second"));
        g.stop();
        tracker.close();
        tracker.wait().await;
    }

    #[tokio::test(start_paused = true)]
    async fn follows_data_and_target_changes() {
        let store = store_with(Vec::new());
        let clock = Arc::new(TestClock {
            base_ms: (DAY + 60) * 1000,
            start: tokio::time::Instant::now(),
        });
        let tracker = TaskTracker::new();
        let live = LiveEit::new();
        let g = EitGenerator::spawn(
            store.clone(),
            target(),
            live.clone(),
            clock,
            &tracker,
            CancellationToken::new(),
        );
        // No data: empty present/following.
        assert_eq!(live.get().tables.len(), 1);
        assert_eq!(present(&live), None);

        store.publish(
            "src",
            data(vec![programme(DAY, DAY + 3600, "Fresh")]),
            Vec::new(),
            DAY,
        );
        tokio::time::sleep(Duration::from_millis(10)).await;
        assert_eq!(present(&live).as_deref(), Some("Fresh"));

        // Another channel that does not exist: empty again, without a new task.
        let mut t = target();
        t.channel = "other".into();
        g.update(t);
        tokio::time::sleep(Duration::from_millis(10)).await;
        assert_eq!(present(&live), None);

        // Present/following switched off.
        let mut t = target();
        t.settings.present_following = false;
        g.update(t);
        tokio::time::sleep(Duration::from_millis(10)).await;
        assert!(live.get().tables.is_empty());
        assert!(!live.get().present_following);

        g.stop();
        tracker.close();
        tracker.wait().await;
    }
}
