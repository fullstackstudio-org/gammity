//! The "never two senders at once" check of the cluster tests that push to a UDP receiver
//! recording the source of every datagram (`cluster_stage`, `cluster_mux`).

#![allow(dead_code, clippy::panic, clippy::unwrap_used)]

use std::net::SocketAddr;
use std::time::{Duration, Instant};

/// Datagrams as the receiver saw them: arrival time and source, in arrival order.
pub type Seen = [(Instant, SocketAddr)];

/// Whether a datagram arrived in the last `window` from a source first heard at or after
/// `since`. After a move the old node's push goes on until it applied the table, so a plain
/// "something arrives" wait can still be satisfied by the old sender.
pub fn hearing_new(seen: &Seen, window: Duration, since: Instant) -> bool {
    let Some((last, from)) = seen.last() else {
        return false;
    };
    last.elapsed() < window
        && seen
            .iter()
            .find(|(_, f)| f == from)
            .is_some_and(|(first, _)| *first >= since)
}

/// Asserts that `what` is never sent by two nodes at once: no datagram of another source lies
/// between two datagrams of one source that arrived less than 200 ms apart (the source was
/// sending on both sides of it).
///
/// The check reads the order of the datagrams, not the gap between two senders: the socket
/// queue keeps the order in which the kernel received them even when the receiving thread is
/// starved, and a move is break-before-make with no minimum gap (under load the old node can
/// apply the table late and its report then reach the controller within 100 ms, so the new
/// sender follows the old one's last datagram by about 100 ms). An overlap of the two senders
/// longer than the datagram interval (tens of ms) interleaves them.
pub fn assert_one_sender(seen: &Seen, what: &str) {
    let window = Duration::from_millis(200);
    for (i, (t, from)) in seen.iter().enumerate() {
        let Some(next) = seen[i + 1..].iter().position(|(_, f)| f == from) else {
            continue;
        };
        let (u, _) = seen[i + 1 + next];
        if next > 0 && u.duration_since(*t) <= window {
            panic!(
                "two nodes sent {what} at once: {} between two datagrams of {from} \
                 {:?} apart; runs:\n{}",
                seen[i + 1].1,
                u.duration_since(*t),
                runs(seen)
            );
        }
    }
}

/// The datagrams as runs of one source: first and last arrival (ms after the first datagram),
/// source, count, and the longest gap between two reads inside the run, for a failure message.
pub fn runs(seen: &Seen) -> String {
    let Some((start, _)) = seen.first() else {
        return String::new();
    };
    let ms = |t: &Instant| t.duration_since(*start).as_millis();
    let mut out = String::new();
    let mut i = 0;
    while i < seen.len() {
        let mut j = i;
        let mut gap = Duration::ZERO;
        while j + 1 < seen.len() && seen[j + 1].1 == seen[i].1 {
            gap = gap.max(seen[j + 1].0.duration_since(seen[j].0));
            j += 1;
        }
        let before = (i > 0).then(|| seen[i].0.duration_since(seen[i - 1].0));
        out.push_str(&format!(
            "  {}..{} ms from {}: {} datagrams, longest gap {:?}, {:?} after the previous run\n",
            ms(&seen[i].0),
            ms(&seen[j].0),
            seen[i].1,
            j - i + 1,
            gap,
            before
        ));
        i = j + 1;
    }
    out
}

/// The check passes the handover seen under load (the new sender's first datagram 111 ms
/// after the old one's last) and fails two senders whose datagrams interleave.
pub fn self_test_handover_vs_overlap() {
    let a: SocketAddr = "127.0.0.1:49645".parse().unwrap();
    let b: SocketAddr = "127.0.0.1:55912".parse().unwrap();
    let t0 = Instant::now();
    let at = |ms: u64| t0 + Duration::from_millis(ms);
    let handover: Vec<_> = (0..10)
        .map(|i| (at(i * 30), a))
        .chain((0..10).map(|i| (at(270 + 111 + i * 30), b)))
        .collect();
    assert_one_sender(&handover, "the test stream");
    let overlap: Vec<_> = (0..10)
        .map(|i| (at(i * 30), a))
        .chain([(at(285), b), (at(300), a), (at(315), b)])
        .collect();
    let caught = std::panic::catch_unwind(|| assert_one_sender(&overlap, "the test stream"));
    assert!(caught.is_err(), "interleaved senders pass the check");
}
