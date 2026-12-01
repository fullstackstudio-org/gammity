//! Randomised partitions of a hot-standby pair (task 15.12): two [`Machine`]s and one
//! witness on a simulated network whose reachability is a partition of `{a, b, w}` that
//! changes at random, with crashes and restarts, heartbeats every 300 ms and a step every
//! 50 ms. Checked at every step:
//!
//! - two actives that reach each other (so, with transitive reachability, two actives that
//!   both reach the witness) last at most one heartbeat round after the partition changed;
//! - after the partition has been stable for `dead_after_ms` plus a margin: with both nodes
//!   up and connected, exactly one is active; a node alone without its peer and the witness
//!   is passive (when witnesses are configured); a node that reaches the witness while its
//!   peer is down or cut off is active.
//!
//! Limits of the model: a heartbeat and its answer are delivered at once (no message is
//! delayed or in flight across a partition change; the stale-report rule of the machine is
//! tested on its own), and reachability is transitive. The one case the pair cannot handle,
//! `a` and `b` cut off from each other while both still reach the witness, gives two actives
//! until the link heals and is not generated here (documented in docs/cluster.md). A preempt
//! hand-over leaves no active for `settle_ms` plus a heartbeat by design; the convergence
//! window covers the longest `preempt_delay_ms` drawn and that gap.

#![allow(clippy::unwrap_used)]

use super::standby_machine::{Machine, Params, Role, Witness};

const DEAD: u64 = 1500;
const HEARTBEAT: u64 = 300;
const STEP: u64 = 50;
/// `settle_ms` of the machines.
const SETTLE_MS: u64 = 400;
/// Longest `preempt_delay_ms` drawn.
const MAX_PREEMPT_DELAY: u64 = 2000;
/// How long a partition must be stable before the convergence checks apply.
const SETTLE: u64 = DEAD + 2 * HEARTBEAT + 4 * STEP + MAX_PREEMPT_DELAY + SETTLE_MS + 2 * HEARTBEAT;
/// How long two connected actives may last after a change.
const RESOLVE: u64 = 2 * HEARTBEAT + 2 * STEP;

/// A small deterministic generator (xorshift64*).
struct Rng(u64);

impl Rng {
    fn next(&mut self) -> u64 {
        let mut x = self.0;
        x ^= x >> 12;
        x ^= x << 25;
        x ^= x >> 27;
        self.0 = x;
        x.wrapping_mul(0x2545_F491_4F6C_DD1D)
    }

    fn below(&mut self, n: u64) -> u64 {
        self.next() % n
    }

    fn chance(&mut self, percent: u64) -> bool {
        self.below(100) < percent
    }
}

/// Component of each of `a`, `b`, `w` in one of the five partitions of three elements.
const PARTITIONS: [[u8; 3]; 5] = [
    [0, 0, 0], // all together
    [0, 0, 1], // {a b} {w}
    [0, 1, 0], // {a w} {b}
    [1, 0, 0], // {b w} {a}
    [0, 1, 2], // all apart
];

struct Node {
    machine: Option<Machine>,
    params: Params,
    down_until: u64,
    phase: u64,
}

impl Node {
    fn up(&self) -> bool {
        self.machine.is_some()
    }

    fn role(&self) -> Option<Role> {
        self.machine.as_ref().map(Machine::role)
    }
}

fn run(seed: u64) {
    let mut rng = Rng(seed | 1);
    let witnesses = !rng.chance(20);
    let pa = u32::try_from(rng.below(3)).unwrap() * 50;
    let pb = u32::try_from(rng.below(3)).unwrap() * 50;
    let params = |id: &str, priority: u32, rng: &mut Rng| Params {
        id: id.to_owned(),
        priority,
        preempt: rng.chance(50),
        dead_after_ms: DEAD,
        preempt_delay_ms: rng.below(3) * (MAX_PREEMPT_DELAY / 2),
        settle_ms: SETTLE_MS,
    };
    let mut nodes = [
        Node {
            params: params("a", pa, &mut rng),
            machine: None,
            down_until: 0,
            phase: rng.below(HEARTBEAT / STEP) * STEP,
        },
        Node {
            params: params("b", pb, &mut rng),
            machine: None,
            down_until: rng.below(3) * 500,
            phase: rng.below(HEARTBEAT / STEP) * STEP,
        },
    ];
    let mut partition = PARTITIONS[0];
    let mut changed_at = 0u64;
    let mut next_change = 2000 + rng.below(8000);
    let mut dual_since: Option<u64> = None;
    let end = 120_000;
    let mut t = 0;
    while t < end {
        // Network changes.
        if t >= next_change {
            let p = PARTITIONS[usize::try_from(rng.below(5)).unwrap()];
            if p != partition {
                partition = p;
                changed_at = t;
            }
            next_change = t + 500 + rng.below(9000);
        }
        // Crashes and restarts.
        for (i, n) in nodes.iter_mut().enumerate() {
            if n.up() && rng.below(4000) == 0 {
                n.machine = None;
                n.down_until = t + 1000 + rng.below(6000);
                if i == 0 || i == 1 {
                    changed_at = changed_at.max(t);
                }
            }
            if !n.up() && t >= n.down_until {
                let mut m = Machine::new(n.params.clone(), t);
                m.set_ready(true);
                n.machine = Some(m);
                changed_at = changed_at.max(t);
            }
        }
        let connected = partition[0] == partition[1];
        let witness_of = |i: usize| {
            if !witnesses {
                Witness::Unconfigured
            } else if partition[i] == partition[2] {
                Witness::Up
            } else {
                Witness::Down
            }
        };
        // Heartbeats: the sender's report reaches the receiver, the answer comes back.
        for from in 0..2 {
            let to = 1 - from;
            if !(t + nodes[from].phase).is_multiple_of(HEARTBEAT) || !connected {
                continue;
            }
            if !(nodes[from].up() && nodes[to].up()) {
                continue;
            }
            let report = nodes[from].machine.as_ref().unwrap().report();
            let w = witness_of(to);
            let receiver = nodes[to].machine.as_mut().unwrap();
            receiver.observe(report, t);
            receiver.step(t, w);
            let answer = receiver.report();
            let w = witness_of(from);
            let sender = nodes[from].machine.as_mut().unwrap();
            sender.observe(answer, t);
            sender.step(t, w);
        }
        for (i, n) in nodes.iter_mut().enumerate() {
            if let Some(m) = n.machine.as_mut() {
                m.step(t, witness_of(i));
            }
        }

        // Invariants.
        let roles = [nodes[0].role(), nodes[1].role()];
        let stable = t.saturating_sub(changed_at);
        let both_active = roles == [Some(Role::Active), Some(Role::Active)];
        if both_active && connected {
            let since = *dual_since.get_or_insert(t);
            assert!(
                t - since <= RESOLVE,
                "seed {seed}: two connected actives for {} ms at {t} ({partition:?})",
                t - since
            );
        } else {
            dual_since = None;
        }
        if stable >= SETTLE {
            match (nodes[0].up(), nodes[1].up(), connected) {
                (true, true, true) => {
                    let actives = roles.iter().filter(|r| **r == Some(Role::Active)).count();
                    assert_eq!(
                        actives, 1,
                        "seed {seed}: {roles:?} at {t} with both connected ({partition:?})"
                    );
                }
                (up_a, up_b, _) => {
                    for (i, up) in [(0, up_a), (1, up_b)] {
                        let peer_reachable = connected && [up_a, up_b][1 - i];
                        if !up || peer_reachable {
                            continue;
                        }
                        if witness_of(i) == Witness::Down {
                            assert_eq!(
                                roles[i],
                                Some(Role::Passive),
                                "seed {seed}: node {i} is alone and active at {t} ({partition:?})"
                            );
                        } else {
                            assert_eq!(
                                roles[i],
                                Some(Role::Active),
                                "seed {seed}: node {i} reaches the witness without its peer and is not active at {t} ({partition:?})"
                            );
                        }
                    }
                }
            }
        }
        t += STEP;
    }
}

#[test]
fn randomised_partitions_never_keep_two_connected_actives_and_converge() {
    for seed in 1..=400u64 {
        run(seed.wrapping_mul(0x9E37_79B9_7F4A_7C15));
    }
}
