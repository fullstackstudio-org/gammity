//! T2-MI decapsulation: round trips against the synthetic encapsulator, corruption handling and
//! property tests. All fixtures are synthetic: untested on real feeds.

use gammity_ts::T2miDecap;
use gammity_ts::packet::TS_PACKET_SIZE;
use gammity_ts::t2mi::testing::{
    Mode, OuterOptions, PlpConfig, PlpInput, T2miBuilder, bb_frames, encapsulate, inner_stream,
    map_to_ts,
};
use proptest::prelude::*;

const PID: u16 = 0x1000;

fn decode(outer: &[u8], plp: u8) -> (Vec<u8>, T2miDecap) {
    let mut decap = T2miDecap::new(PID, plp);
    let mut out = Vec::new();
    decap.push(outer, &mut out);
    (out, decap)
}

fn single(config: PlpConfig, inner: &[u8], options: &OuterOptions) -> Vec<u8> {
    encapsulate(
        &[PlpInput {
            config,
            inner: inner.to_vec(),
        }],
        options,
    )
}

fn packets(data: &[u8]) -> Vec<&[u8]> {
    data.as_chunks::<TS_PACKET_SIZE>()
        .0
        .iter()
        .map(|p| p.as_slice())
        .collect()
}

/// True when `needle` is a subsequence of `haystack` (packet-wise).
fn is_subsequence(needle: &[u8], haystack: &[u8]) -> bool {
    let mut hay = packets(haystack).into_iter();
    packets(needle).into_iter().all(|n| hay.any(|h| h == n))
}

fn no_other_pids() -> OuterOptions {
    let mut options = OuterOptions::new(PID);
    options.other_every = 0;
    options
}

#[test]
fn round_trip_all_formats() {
    let inner = inner_stream(1500, 11);
    for mode in [Mode::Normal, Mode::HighEfficiency] {
        for npd in [false, true] {
            for issyi in [false, true] {
                for field in [188, 1000, 1337, 3001, 7999] {
                    for align in [false, true] {
                        let config = PlpConfig::new(7)
                            .mode(mode)
                            .npd(npd)
                            .issyi(issyi)
                            .data_field_bytes(field);
                        let mut options = OuterOptions::new(PID);
                        options.align = align;
                        let outer = single(config, &inner, &options);
                        let (out, decap) = decode(&outer, 7);
                        let label =
                            format!("{mode:?} npd={npd} issy={issyi} field={field} align={align}");
                        assert!(out == inner, "round trip differs: {label}");
                        let stats = decap.stats();
                        assert_eq!(stats.crc_errors, 0, "{label}");
                        assert_eq!(stats.count_gaps, 0, "{label}");
                        assert_eq!(stats.crc8_errors, 0, "{label}");
                        assert_eq!(stats.carry_mismatches, 0, "{label}");
                        assert_eq!(stats.ts_errors, 0, "{label}");
                        if npd {
                            assert!(stats.null_packets_restored > 0, "{label}");
                        } else {
                            assert_eq!(stats.null_packets_restored, 0, "{label}");
                        }
                    }
                }
            }
        }
    }
}

#[test]
fn user_packets_split_across_frames() {
    // 1000 is not a multiple of the 188-byte record, so records straddle frame borders.
    let inner = inner_stream(300, 5);
    let config = PlpConfig::new(0).data_field_bytes(1000);
    let frames = bb_frames(&config, &inner);
    assert!(frames.len() > 10);
    let outer = single(config, &inner, &OuterOptions::new(PID));
    let (out, _) = decode(&outer, 0);
    assert_eq!(out, inner);
}

#[test]
fn several_plps_are_separated() {
    let a = inner_stream(400, 1);
    let b = inner_stream(500, 2);
    let c = inner_stream(300, 3);
    let plps = [
        PlpInput {
            config: PlpConfig::new(0).data_field_bytes(1501),
            inner: a.clone(),
        },
        PlpInput {
            config: PlpConfig::new(1)
                .mode(Mode::HighEfficiency)
                .npd(true)
                .issyi(true)
                .data_field_bytes(2222),
            inner: b.clone(),
        },
        PlpInput {
            config: PlpConfig::new(200).npd(true).data_field_bytes(900),
            inner: c.clone(),
        },
    ];
    let outer = encapsulate(&plps, &OuterOptions::new(PID));
    for (plp, expected) in [(0, &a), (1, &b), (200, &c)] {
        let (out, decap) = decode(&outer, plp);
        assert!(&out == expected, "plp {plp}");
        let seen: Vec<u8> = decap.plps_seen().iter().map(|p| p.plp).collect();
        assert_eq!(seen, vec![0, 1, 200]);
        assert_eq!(decap.stats().count_gaps, 0);
    }
    // A PLP that does not exist yields nothing.
    let (out, decap) = decode(&outer, 9);
    assert!(out.is_empty());
    assert_eq!(decap.stats().plp_frames, 0);
    assert!(decap.stats().bb_frames > 0);
}

#[test]
fn other_packet_types_are_counted_and_skipped() {
    let inner = inner_stream(100, 4);
    let outer = single(PlpConfig::new(0), &inner, &OuterOptions::new(PID));
    let (out, decap) = decode(&outer, 0);
    assert_eq!(out, inner);
    assert!(decap.stats().other_packets > 0);
    assert_eq!(
        decap.stats().t2mi_packets,
        decap.stats().other_packets + decap.stats().bb_frames
    );
}

#[test]
fn input_chunking_does_not_matter() {
    let inner = inner_stream(700, 8);
    let config = PlpConfig::new(3).mode(Mode::HighEfficiency).npd(true);
    let outer = single(config, &inner, &OuterOptions::new(PID));
    for size in [7 * TS_PACKET_SIZE, TS_PACKET_SIZE] {
        let mut decap = T2miDecap::new(PID, 3);
        let mut out = Vec::new();
        for chunk in outer.chunks(size) {
            decap.push(chunk, &mut out);
        }
        assert_eq!(out, inner);
    }
}

#[test]
fn flipped_payload_byte_drops_the_packet_and_resyncs() {
    let inner = inner_stream(600, 21);
    for mode in [Mode::Normal, Mode::HighEfficiency] {
        let config = PlpConfig::new(0).mode(mode).data_field_bytes(1000);
        let mut outer = single(config, &inner, &no_other_pids());
        // Flip one byte in the payload of the 20th outer packet: the T2-MI CRC-32 must fail.
        outer[20 * TS_PACKET_SIZE + 100] ^= 0x40;
        let (out, decap) = decode(&outer, 0);
        let stats = decap.stats();
        assert!(stats.crc_errors >= 1, "{mode:?}");
        assert!(stats.count_gaps >= 1, "{mode:?}");
        assert!(!out.is_empty());
        assert!(out.len() < inner.len(), "{mode:?}");
        // Nothing but genuine inner packets, in order.
        assert!(is_subsequence(&out, &inner), "{mode:?}: garbage emitted");
    }
}

#[test]
fn flipped_crc_field_itself_is_detected() {
    let inner = inner_stream(200, 2);
    let config = PlpConfig::new(0).data_field_bytes(500);
    let mut builder = T2miBuilder::new();
    let frames = bb_frames(&config, &inner);
    let mut t2mi: Vec<Vec<u8>> = frames
        .iter()
        .map(|f| builder.baseband_packet(0, f))
        .collect();
    let last = t2mi[3].len() - 1;
    t2mi[3][last] ^= 0x01;
    let outer = map_to_ts(&t2mi, &no_other_pids());
    let (out, decap) = decode(&outer, 0);
    assert_eq!(decap.stats().crc_errors, 1);
    assert_eq!(decap.stats().count_gaps, 1);
    assert!(is_subsequence(&out, &inner));
    assert!(out.len() < inner.len());
}

#[test]
fn dropped_outer_packets_never_produce_garbage() {
    let inner = inner_stream(900, 33);
    for mode in [Mode::Normal, Mode::HighEfficiency] {
        for (npd, align) in [(false, false), (true, true), (true, false)] {
            let config = PlpConfig::new(0)
                .mode(mode)
                .npd(npd)
                .issyi(npd)
                .data_field_bytes(1000);
            let mut options = OuterOptions::new(PID);
            options.align = align;
            let outer = single(config, &inner, &options);
            let total = outer.len() / TS_PACKET_SIZE;
            // Drop a spread of outer packets (gaps of 1 to 3 packets).
            for victim in (3..total - 3).step_by(5) {
                for len in 1..=3 {
                    let mut damaged = Vec::new();
                    for (i, p) in packets(&outer).into_iter().enumerate() {
                        if i < victim || i >= victim + len {
                            damaged.extend_from_slice(p);
                        }
                    }
                    let (out, _) = decode(&damaged, 0);
                    assert!(
                        is_subsequence(&out, &inner),
                        "garbage: {mode:?} npd={npd} victim={victim} len={len}"
                    );
                }
            }
        }
    }
}

#[test]
fn whole_t2mi_packet_lost_resets_the_split_record() {
    let inner = inner_stream(300, 17);
    for mode in [Mode::Normal, Mode::HighEfficiency] {
        let config = PlpConfig::new(0).mode(mode).data_field_bytes(1000);
        let frames = bb_frames(&config, &inner);
        for victim in 1..frames.len() - 1 {
            let mut builder = T2miBuilder::new();
            let t2mi: Vec<Vec<u8>> = frames
                .iter()
                .map(|f| builder.baseband_packet(0, f))
                .enumerate()
                .filter(|(i, _)| *i != victim)
                .map(|(_, p)| p)
                .collect();
            let outer = map_to_ts(&t2mi, &no_other_pids());
            let (out, decap) = decode(&outer, 0);
            let stats = decap.stats();
            assert_eq!(stats.count_gaps, 1, "{mode:?} victim {victim}");
            assert_eq!(stats.lost_t2mi_packets, 1);
            assert!(is_subsequence(&out, &inner), "{mode:?} victim {victim}");
            // Roughly one frame worth (5 packets) plus a split record is lost, no more.
            let lost = (inner.len() - out.len()) / TS_PACKET_SIZE;
            assert!(
                (1..=12).contains(&lost),
                "{mode:?} victim {victim}: {lost} lost"
            );
        }
    }
}

#[test]
fn recovers_after_loss() {
    let inner = inner_stream(1200, 6);
    let config = PlpConfig::new(0).data_field_bytes(1000);
    let outer = single(config, &inner, &no_other_pids());
    let mut damaged = Vec::new();
    for (i, p) in packets(&outer).into_iter().enumerate() {
        if i != 30 {
            damaged.extend_from_slice(p);
        }
    }
    let (out, decap) = decode(&damaged, 0);
    assert!(decap.stats().ts_errors >= 1);
    // The tail of the stream decodes again after the resync.
    let tail = &inner[inner.len() - 100 * TS_PACKET_SIZE..];
    assert!(out.ends_with(tail));
}

#[test]
fn bbheader_crc_error_and_unsupported_frames() {
    let inner = inner_stream(100, 12);
    let config = PlpConfig::new(0).data_field_bytes(1000);
    let mut frames = bb_frames(&config, &inner);
    frames[1][5] ^= 0x01; // inside the header: CRC-8 mismatch
    let mut builder = T2miBuilder::new();
    let t2mi: Vec<Vec<u8>> = frames
        .iter()
        .map(|f| builder.baseband_packet(0, f))
        .collect();
    let outer = map_to_ts(&t2mi, &OuterOptions::new(PID));
    let (out, decap) = decode(&outer, 0);
    assert_eq!(decap.stats().bad_frames, 1);
    assert!(is_subsequence(&out, &inner));
    assert!(out.len() < inner.len());
}

#[test]
fn generic_stream_frames_are_unsupported() {
    let inner = inner_stream(40, 12);
    let config = PlpConfig::new(0).data_field_bytes(1000);
    let mut frames = bb_frames(&config, &inner);
    // MATYPE-1 TS/GS = 01 (GSE style) and a header CRC-8 that matches again.
    frames[0][0] = (frames[0][0] & 0x3F) | 0x40;
    frames[0][9] = gammity_ts::t2mi::crc8(&frames[0][..9]);
    let mut builder = T2miBuilder::new();
    let t2mi: Vec<Vec<u8>> = frames
        .iter()
        .map(|f| builder.baseband_packet(0, f))
        .collect();
    let outer = map_to_ts(&t2mi, &OuterOptions::new(PID));
    let (_, decap) = decode(&outer, 0);
    assert_eq!(decap.stats().unsupported_frames, 1);
}

#[test]
fn crc8_chain_mismatch_is_counted_but_not_fatal() {
    let inner = inner_stream(60, 14);
    let config = PlpConfig::new(0).data_field_bytes(1000);
    let frames = bb_frames(&config, &inner);
    // Break the CRC-8 byte at the start of the second user packet of the first frame.
    let mut frame = frames[0].clone();
    frame[10 + 188] ^= 0xFF;
    let mut builder = T2miBuilder::new();
    let mut t2mi = vec![builder.baseband_packet(0, &frame)];
    t2mi.extend(frames[1..].iter().map(|f| builder.baseband_packet(0, f)));
    let outer = map_to_ts(&t2mi, &OuterOptions::new(PID));
    let (out, decap) = decode(&outer, 0);
    assert_eq!(decap.stats().crc8_errors, 1);
    assert_eq!(out, inner);
}

#[test]
fn ignores_other_pids_and_bad_sync() {
    let inner = inner_stream(50, 1);
    let outer = single(PlpConfig::new(0), &inner, &OuterOptions::new(PID));
    let mut decap = T2miDecap::new(PID + 1, 0);
    let mut out = Vec::new();
    assert_eq!(decap.push(&outer, &mut out), 0);
    assert_eq!(decap.stats().ts_packets, 0);
    // Trailing partial packet and a bad sync byte are skipped without panic.
    let mut decap = T2miDecap::new(PID, 0);
    let mut bad = outer.clone();
    bad[0] = 0x00;
    bad.extend_from_slice(&[0x47, 1, 2]);
    decap.push(&bad, &mut out);
}

/// Opt-in: decode a real T2-MI capture. `GAMMITY_T2MI_SAMPLE` is the file, `GAMMITY_T2MI_PID`
/// the T2-MI PID (decimal or `0x..`) and `GAMMITY_T2MI_PLP` the PLP (default 0). Never part of
/// the repo; there was no real feed when this was written.
#[test]
fn real_capture_sample() {
    let Ok(path) = std::env::var("GAMMITY_T2MI_SAMPLE") else {
        eprintln!("GAMMITY_T2MI_SAMPLE not set: skipping the real capture test");
        return;
    };
    let pid_text = std::env::var("GAMMITY_T2MI_PID").expect("set GAMMITY_T2MI_PID");
    let pid: u16 = match pid_text.strip_prefix("0x") {
        Some(hex) => u16::from_str_radix(hex, 16).expect("GAMMITY_T2MI_PID"),
        None => pid_text.parse().expect("GAMMITY_T2MI_PID"),
    };
    let plp: u8 = std::env::var("GAMMITY_T2MI_PLP")
        .ok()
        .and_then(|v| v.parse().ok())
        .unwrap_or(0);
    let data = std::fs::read(&path).expect("read GAMMITY_T2MI_SAMPLE");
    let mut decap = T2miDecap::new(pid, plp);
    let mut out = Vec::new();
    decap.push(&data, &mut out);
    let stats = decap.stats();
    eprintln!("stats: {stats:?}\nplps: {:?}", decap.plps_seen());
    assert!(stats.t2mi_packets > 0, "no T2-MI packets on PID {pid:#x}");
    assert!(stats.inner_packets > 0, "no inner packets for PLP {plp}");
    assert_eq!(out.len() % TS_PACKET_SIZE, 0);
    assert!(
        out.as_chunks::<TS_PACKET_SIZE>()
            .0
            .iter()
            .all(|p| p[0] == 0x47)
    );
    assert!(
        stats.crc_errors * 100 <= stats.t2mi_packets,
        "too many CRC errors"
    );
}

proptest! {
    #![proptest_config(ProptestConfig::with_cases(200))]

    /// Arbitrary bytes, even on the right PID with a plausible header, never panic and only
    /// ever produce whole, sync-aligned packets.
    #[test]
    fn random_bytes_never_panic(
        data in prop::collection::vec(any::<u8>(), 0..6000),
        pusi in any::<bool>(),
    ) {
        let mut decap = T2miDecap::new(PID, 0);
        let mut out = Vec::new();
        let mut stream = Vec::new();
        for (i, chunk) in data.chunks(184).enumerate() {
            let flags = 0x10 | (u8::from(pusi && i % 2 == 0) << 6);
            let mut packet = vec![0x47, flags, 0x00, 0x10 | (i as u8 & 0x0F)];
            packet.extend_from_slice(chunk);
            packet.resize(TS_PACKET_SIZE, 0xFF);
            stream.extend_from_slice(&packet);
        }
        decap.push(&stream, &mut out);
        prop_assert_eq!(out.len() % TS_PACKET_SIZE, 0);
        prop_assert!(out.as_chunks::<TS_PACKET_SIZE>().0.iter().all(|p| p[0] == 0x47));
        // Totally arbitrary bytes too (unaligned, wrong sync).
        decap.push(&data, &mut out);
    }

    /// A valid stream with random byte flips and packet drops never panics, and every emitted
    /// packet is a genuine one from the input, in order.
    #[test]
    fn damaged_streams_never_emit_garbage(
        seed in 1u64..1000,
        flips in prop::collection::vec((any::<prop::sample::Index>(), 1u8..=255), 0..6),
        drops in prop::collection::vec(any::<prop::sample::Index>(), 0..4),
        hem in any::<bool>(),
        npd in any::<bool>(),
        align in any::<bool>(),
    ) {
        let inner = inner_stream(250, seed);
        let mode = if hem { Mode::HighEfficiency } else { Mode::Normal };
        let config = PlpConfig::new(0).mode(mode).npd(npd).data_field_bytes(777);
        let mut options = OuterOptions::new(PID);
        options.align = align;
        let mut outer = single(config, &inner, &options);
        for (index, mask) in &flips {
            let i = index.index(outer.len());
            outer[i] ^= mask;
        }
        let total = outer.len() / TS_PACKET_SIZE;
        let dropped: Vec<usize> = drops.iter().map(|d| d.index(total)).collect();
        let mut damaged = Vec::new();
        for (i, p) in packets(&outer).into_iter().enumerate() {
            if !dropped.contains(&i) {
                damaged.extend_from_slice(p);
            }
        }
        let (out, _) = decode(&damaged, 0);
        prop_assert_eq!(out.len() % TS_PACKET_SIZE, 0);
        prop_assert!(is_subsequence(&out, &inner));
    }
}
