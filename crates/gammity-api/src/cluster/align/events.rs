//! The events of alignment: `align_lost`, `align_restored` and `align_retarget`.
//!
//! [`Watch`] follows the state of every aligned stream of this node once a second. A stream
//! is *lost* when it has been in a state that says the group does not hold it
//! ([`is_lost_state`]) for [`LOST_AFTER`] without a break; then `align_lost` goes out once,
//! with the state and the reason of that moment. When the stream returns to `aligned` or
//! `converging`, `align_restored` follows (and only after an `align_lost`). A stream that is
//! alone, off, unsupported or fed by a member is neither: it keeps what it had.
//!
//! The moves of the group target come from the decider ([`super::decider::RetargetEvent`]) and
//! go out as `align_retarget` on the controller.

use std::collections::HashMap;
use std::time::Duration;

use gammity_core::align::{AlignReason, AlignState};
use gammity_core::{StreamEvent, StreamEventKind, StreamId};
use tokio::time::Instant;

use super::decider::RetargetEvent;
use super::{Align, LocalStream};
use crate::ApiState;

/// A bad state must last this long before `align_lost` is sent.
pub const LOST_AFTER: Duration = Duration::from_secs(10);

/// Whether `state` says the group does not hold the stream: too late, too early, without a
/// plan, on another timeline or without memory for its buffer.
#[must_use]
pub fn is_lost_state(state: AlignState) -> bool {
    matches!(
        state,
        AlignState::Behind
            | AlignState::Ahead
            | AlignState::NoPlan
            | AlignState::DifferentSource
            | AlignState::NoMemory
    )
}

/// What [`Watch::observe`] was given for one stream.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Seen {
    /// The stream id.
    pub stream: String,
    /// Its state.
    pub state: AlignState,
    /// Why it is not aligned.
    pub reason: Option<AlignReason>,
    /// The time behind or beyond, milliseconds.
    pub reason_ms: Option<u64>,
}

/// A change that is an event.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Transition {
    /// The stream was in a bad state for [`LOST_AFTER`].
    Lost(Seen),
    /// The stream is aligned (or converging) again after `align_lost`.
    Restored(String),
}

#[derive(Debug, Clone)]
struct Track {
    state: AlignState,
    /// Unix milliseconds of the last change of state.
    changed_ms: u64,
    /// Since when the state has been bad without a break.
    bad_since: Option<Instant>,
    /// `align_lost` was sent and not yet answered by `align_restored`.
    lost: bool,
}

/// See the module documentation.
#[derive(Debug, Default)]
pub struct Watch {
    tracks: HashMap<String, Track>,
}

impl Watch {
    /// Takes the states of `seen` at `now` (`now_ms`: Unix milliseconds) and returns the
    /// events that follow. Streams that are not in `seen` are forgotten.
    pub fn observe(&mut self, now: Instant, now_ms: u64, seen: &[Seen]) -> Vec<Transition> {
        self.tracks
            .retain(|stream, _| seen.iter().any(|s| s.stream == *stream));
        let mut out = Vec::new();
        for s in seen {
            let t = self.tracks.entry(s.stream.clone()).or_insert(Track {
                state: s.state,
                changed_ms: now_ms,
                bad_since: None,
                lost: false,
            });
            if t.state != s.state {
                t.state = s.state;
                t.changed_ms = now_ms;
            }
            if is_lost_state(s.state) {
                let since = *t.bad_since.get_or_insert(now);
                if !t.lost && now.saturating_duration_since(since) >= LOST_AFTER {
                    t.lost = true;
                    out.push(Transition::Lost(s.clone()));
                }
                continue;
            }
            t.bad_since = None;
            if t.lost && matches!(s.state, AlignState::Aligned | AlignState::Converging) {
                t.lost = false;
                out.push(Transition::Restored(s.stream.clone()));
            }
        }
        out
    }

    /// When the state of `stream` last changed (Unix milliseconds), as far as this run saw.
    #[must_use]
    pub fn changed_ms(&self, stream: &str) -> Option<u64> {
        self.tracks.get(stream).map(|t| t.changed_ms)
    }
}

fn seen_of(l: &LocalStream) -> Seen {
    let f = &l.status.facts;
    Seen {
        stream: l.stream.clone(),
        state: f.state,
        reason: f.reason,
        reason_ms: f.reason_ms,
    }
}

/// The text of `align_lost`.
#[must_use]
pub fn lost_text(s: &Seen) -> String {
    if s.state == AlignState::NoMemory {
        return "no_memory: the alignment memory budget of this server (settings.align.memory_mb) is spent, so it plays with its shortest delay".to_owned();
    }
    let mut text = s.state.as_str().to_owned();
    if let Some(r) = s.reason {
        text.push_str(": ");
        text.push_str(r.as_str());
        if let Some(ms) = s.reason_ms {
            text.push_str(&format!(" ({ms} ms)"));
        }
    }
    text
}

/// The text of `align_retarget`: both targets, the pause or skip they make and who asked.
#[must_use]
pub fn retarget_text(e: &RetargetEvent) -> String {
    let ms = |us: i64| us / 1000;
    let change = ms(e.to_us) - ms(e.from_us);
    let effect = match change {
        0 => "no pause or skip".to_owned(),
        c if c > 0 => format!("pause {c} ms"),
        c => format!("skip {} ms", -c),
    };
    let by = if e.by == "auto" {
        "the automatic rise".to_owned()
    } else {
        format!("requested by {}", e.by)
    };
    format!(
        "target {} ms -> {} ms ({effect}), {by}",
        ms(e.from_us),
        ms(e.to_us)
    )
}

impl Align {
    /// When the state of `stream` last changed (Unix milliseconds).
    #[must_use]
    pub fn state_changed_ms(&self, stream: &str) -> Option<u64> {
        self.watch().changed_ms(stream)
    }

    /// Once a second: the events of this node's aligned streams and of the decider.
    pub fn send_events(&self, api: &ApiState) {
        let now_ms = crate::peer::auth::now_ms();
        let streams = self.local().map(|s| s.streams()).unwrap_or_default();
        let seen: Vec<Seen> = streams.iter().map(seen_of).collect();
        let transitions = self.watch().observe(Instant::now(), now_ms, &seen);
        let events = api.runtime().events();
        for t in transitions {
            let (stream, kind, reason) = match t {
                Transition::Lost(s) => {
                    let reason = lost_text(&s);
                    (s.stream, StreamEventKind::AlignLost, reason)
                }
                Transition::Restored(stream) => (
                    stream,
                    StreamEventKind::AlignRestored,
                    "aligned with the group again".to_owned(),
                ),
            };
            events.send(StreamEvent {
                stream: StreamId::new(&stream),
                kind,
                input: None,
                from: None,
                reason,
                at_ms: now_ms,
                switch: None,
            });
        }
        for e in self.take_retarget_events() {
            let local = streams.iter().find(|l| l.key == e.key);
            events.send(StreamEvent {
                stream: StreamId::new(local.map_or("", |l| l.stream.as_str())),
                kind: StreamEventKind::AlignRetarget,
                input: local.is_none().then(|| e.key.clone()),
                from: None,
                reason: retarget_text(&e),
                at_ms: now_ms,
                switch: None,
            });
        }
    }
}

#[cfg(test)]
mod tests;
