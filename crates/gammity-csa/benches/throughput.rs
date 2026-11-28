//! Throughput of descrambling and scrambling, single core: `cargo bench -p gammity-csa`.
//!
//! Packets are full 184-byte payloads with both parities mixed. Figures count whole
//! 188-byte TS packets. No external benchmark framework: a fixed time budget per case,
//! reporting the best of several runs.

use std::hint::black_box;
use std::time::{Duration, Instant};

use gammity_csa::{
    Key, KeyPair, PACKET_SIZE, Packet, Parity, descramble_packets, reference, scramble_packets,
};

fn packets(count: usize) -> Vec<Packet> {
    (0..count)
        .map(|i| {
            let mut p = [0u8; PACKET_SIZE];
            for (j, b) in p.iter_mut().enumerate() {
                *b = (i * 131 + j * 17) as u8;
            }
            p[..4].copy_from_slice(&[0x47, 0x01, 0x00, 0x10]);
            p
        })
        .collect()
}

/// Runs `f` over `batch` packets repeatedly for about `budget`, five times; returns the
/// best packets-per-second.
fn measure(batch: usize, budget: Duration, mut f: impl FnMut(&mut [Packet])) -> f64 {
    let mut data = packets(batch);
    let mut best = 0f64;
    for _ in 0..5 {
        let start = Instant::now();
        let mut done = 0usize;
        while start.elapsed() < budget {
            f(black_box(&mut data));
            done += batch;
        }
        best = best.max(done as f64 / start.elapsed().as_secs_f64());
    }
    best
}

fn report(name: &str, batch: usize, pps: f64) {
    let bytes = pps * PACKET_SIZE as f64;
    println!(
        "{name:<22} batch {batch:>5}: {:>8.1} MB/s  {:>7.0} Mbit/s  {:>9.0} packets/s",
        bytes / 1e6,
        bytes * 8.0 / 1e6,
        pps
    );
}

fn main() {
    // `cargo test --benches` runs this with `--bench` absent; keep that quick.
    let quick = !std::env::args().any(|a| a == "--bench");
    let budget = Duration::from_millis(if quick { 5 } else { 300 });

    let even = Key::new([0x11, 0x22, 0x33, 0x66, 0x44, 0x55, 0x66, 0xFF]);
    let odd = Key::new([0x99, 0x88, 0x77, 0xA8, 0x66, 0x55, 0x44, 0xFF]);
    let keys = KeyPair::new(even.clone(), odd.clone());

    for batch in [1, 4, 7, 64, 1024] {
        let pps = measure(batch, budget, |data| {
            let (a, b) = data.split_at_mut(data.len() / 2);
            scramble_packets(a, &even, Parity::Even);
            scramble_packets(b, &odd, Parity::Odd);
            descramble_packets(data, &keys);
        });
        // Each iteration scrambles and descrambles every packet once.
        report("scramble+descramble", batch, pps);
    }

    let mut scrambled = packets(1024);
    let (a, b) = scrambled.split_at_mut(512);
    scramble_packets(a, &even, Parity::Even);
    scramble_packets(b, &odd, Parity::Odd);
    for batch in [1, 4, 7, 64, 1024] {
        let pps = measure(batch, budget, |data| {
            // Restore scrambled input every round (cheap compared with descrambling).
            data.copy_from_slice(&scrambled[..data.len()]);
            descramble_packets(data, &keys);
        });
        report("descramble", batch, pps);
    }
    for batch in [1, 4, 7, 64, 1024] {
        let pps = measure(batch, budget, |data| {
            for p in data.iter_mut() {
                p[3] &= 0x3F;
            }
            scramble_packets(data, &even, Parity::Even);
        });
        report("scramble", batch, pps);
    }
    let pps = measure(64, budget, |data| {
        for p in data.iter_mut() {
            reference::descramble_payload(&even, &mut p[4..]);
        }
    });
    report("reference descramble", 64, pps);
}
