//! Events of stable inputs: `input_stalled`, `mirror_down` and `buffer_underrun`.
//!
//! The stable sources and the fetching drivers only count (their reports are shared over
//! restarts and between streams); this watcher compares the counters of every input once per
//! stats tick and turns the increases into stream events, so they reach the event log, the
//! alerts and the webhooks like any other event of the stream.

use std::collections::HashMap;

use gammity_core::{RuntimeRegistry, StreamEvent, StreamEventKind};

/// Last seen counters of one input.
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
struct Seen {
    underruns: u64,
    stalls: u64,
    mirror_down: u64,
}

/// Remembers the counters between ticks; see the module documentation.
#[derive(Debug, Default)]
pub(crate) struct StableEvents {
    seen: HashMap<(String, String), Seen>,
}

impl StableEvents {
    /// Compares the counters of every stable or fetching input with the last tick and sends
    /// an event for each increase. The first look at an input only records its counters.
    pub(crate) fn tick(&mut self, runtime: &RuntimeRegistry, now_ms: u64) {
        let streams = runtime.streams();
        let mut alive = Vec::new();
        for (sid, rt) in streams.iter() {
            for input in &rt.inputs {
                let Some(factory) = input.factory.as_ref() else {
                    continue;
                };
                let stable = factory.stable_report();
                let fetch = factory.fetch_report();
                if stable.is_none() && fetch.is_none() {
                    continue;
                }
                // The fetch reports of every source: the input's own and, for a stable input, those
                // of its redundant partners too.
                let fetches: Vec<_> = match &stable {
                    Some(s) => s.members.iter().filter_map(|m| m.fetch.clone()).collect(),
                    None => fetch.iter().cloned().collect(),
                };
                let now = Seen {
                    underruns: stable.as_ref().map_or(0, |s| s.underruns.get()),
                    stalls: stable.as_ref().map_or(0, |s| s.long_stalls.get()),
                    mirror_down: fetches.iter().map(|f| f.mirror_down_events.get()).sum(),
                };
                let key = (sid.as_str().to_owned(), input.id.clone());
                alive.push(key.clone());
                let Some(before) = self.seen.insert(key, now) else {
                    continue;
                };
                let send = |kind: StreamEventKind, reason: String| {
                    runtime.events().send(StreamEvent {
                        stream: sid.clone(),
                        kind,
                        input: Some(input.id.clone()),
                        from: None,
                        reason,
                        at_ms: now_ms,
                        switch: None,
                    });
                };
                if now.underruns > before.underruns {
                    let held = stable.as_ref().map_or(0, |s| s.delay.as_secs());
                    send(
                        StreamEventKind::BufferUnderrun,
                        format!("the {held} s delay buffer ran dry; holding until it refills"),
                    );
                }
                if now.stalls > before.stalls {
                    send(
                        StreamEventKind::InputStalled,
                        "the source delivered nothing for longer than the hold time".into(),
                    );
                }
                if now.mirror_down > before.mirror_down {
                    let down: Vec<String> = fetches
                        .iter()
                        .flat_map(|f| f.mirrors())
                        .filter(|m| !m.up)
                        .map(|m| m.label)
                        .collect();
                    send(
                        StreamEventKind::MirrorDown,
                        if down.is_empty() {
                            "a mirror failed twice in a row".into()
                        } else {
                            format!("mirror down: {}", down.join(", "))
                        },
                    );
                }
            }
        }
        self.seen.retain(|k, _| alive.contains(k));
    }
}
