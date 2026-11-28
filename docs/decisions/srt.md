# SRT: interop proof of srt-tokio against libsrt (AD-4, task 1.6)

Status: **receiving (SRT input) passed**, **sending (SRT output, task 3.2) did not pass**.
Date: 2026-11-27.

## Why

AD-4 chooses `srt-tokio` (pure Rust, no C dependency) behind our own transport layer, on condition that an
interop proof against libsrt succeeds: with a passphrase and 2% packet loss. If the proof fails, the decision
goes back to the architect (fallback: libsrt behind cargo feature `srt-libsrt`).

## Setup

- Versions: `srt-tokio` 0.4.4 / `srt-protocol` 0.4.4 (crates.io, Apache-2.0); libsrt 1.5.4
  (`srt-live-transmit` and ffmpeg 8.0.1 from Ubuntu 26.04); TSDuck 3.45 for the CC check.
- Test machine: the Linux VM (4 cores).
- Network: the libsrt side runs in its own network namespace, connected through a veth pair.
  `tc netem` on both veth ends: **2% loss and 10 ms delay per direction** (RTT ~20 ms). This leaves
  loopback and other tests on the VM untouched. Everything is cleaned up afterwards.
- Stream: 25 s H.264 + AAC, ~4 Mbit/s, 13.2 MB, made with ffmpeg (`testsrc2`). Sent in real time
  (`tsp -P regulate` for srt-live-transmit, `ffmpeg -re` for ffmpeg). SRT latency 200 ms on both sides.
- Check: `tsp -P continuity` on what arrives (continuity errors = unrecovered losses or
  corruption), plus the number of bytes.
- Reproduce:
  ```sh
  cargo build --release -p gammity-srt --example srtprobe
  scripts/srt-interop-proof.sh target/release/examples/srtprobe 2 10   # as root, Linux only
  ```
  `srtprobe` uses srt-tokio directly (without the gammity layer), so the proof measures the library.

The tables below come from the second run (with the MSS fix). A third run with the checked-in
`srtprobe` example gave the same picture: all receive scenarios 0 CC errors; caller sender
120 and 106 CC errors; listener sender 10,528 and 5,264 bytes.

## Found and fixed in the transport layer

1. **MSS in the handshake.** srt-tokio puts its payload size (1316) in the MSS field of the handshake,
   where libsrt expects the segment size (1500). A libsrt sender then computes with a maximum of 1272 bytes
   of payload and refuses every message of 1316/1456 bytes ("Message length can't fit into a single data
   packet"): **a libsrt listener sent nothing to an srt-tokio caller** (0 bytes in the first run).
   Fix in `gammity-srt`: always advertise MSS 1500 (`sender.max_payload_size = 1500`). We never send more
   than 1316 bytes per message ourselves, so this does not affect our own packets.
2. **Panic on an encryption mismatch.** The listener handshake of srt-protocol 0.4 calls
   `unimplemented!()` when the key length differs or when an encrypted caller connects to an
   unencrypted listener. `SrtRequest::accept` checks that up front, rejects the caller with a
   real SRT reject code and (like libsrt) adopts the key length of the caller.
3. **Accepted connections live as long as the listener.** Documented on `SrtServer`; the input
   holds on to the listener as long as there is a sender.

## Results (2% loss + 10 ms per direction)

Received by srt-tokio (the direction of the SRT input):

| Scenario | Passphrase | Received | CC errors | Retransmissions received |
|---|---|---|---|---|
| srt-live-transmit caller → srt-tokio listener | none | 13,106,912 B | 0 | 166 |
| srt-live-transmit caller → srt-tokio listener | AES-128 | 13,134,576 B | 0 | 163 |
| srt-live-transmit caller → srt-tokio listener | AES-256 | 13,162,240 B | 0 | 187 |
| srt-tokio caller → srt-live-transmit listener | none | 12,662,832 B ¹ | 0 | 172 |
| srt-tokio caller → srt-live-transmit listener | AES-128 | 12,662,832 B ¹ | 0 | 174 |
| srt-tokio caller → srt-live-transmit listener | AES-192 | 12,662,832 B ¹ | 0 | 186 |
| ffmpeg caller → srt-tokio listener | none | 13,182,560 B | 0 | 214 |
| ffmpeg caller → srt-tokio listener | AES-128 | 13,146,276 B | 0 | 223 |
| srt-tokio caller → ffmpeg listener | none | 13,156,804 B | 0 | 228 |
| srt-tokio caller → ffmpeg listener | AES-128 | 13,148,908 B | 0 | 221 |

Out of 13,187,448 bytes. ¹ srt-live-transmit as listener discards input until the caller is connected
(~1 s); the difference is at the start, not in the middle (0 CC errors). The other small differences
are at the end: when closing, the last packets are lost (no gaps in the middle of the stream).

Wrong password:

- libsrt caller → srt-tokio listener: libsrt reports `ERROR:BADSECRET` / "Incorrect passphrase"; in gammity
  the caller is rejected with status `Failed { reason: "rejected caller …: wrong passphrase" }`, the
  listener keeps running.
- srt-tokio caller → libsrt listener: within ~50 ms "Remote rejected connection: wrong password";
  gammity status `Failed { reason: "SRT connection rejected: wrong passphrase" }`, retry with backoff.

Sent by srt-tokio (the direction of the SRT output, task 3.2):

| Scenario | Passphrase | Received by libsrt | CC errors |
|---|---|---|---|
| srt-tokio caller → srt-live-transmit listener | none | 12,974,444 B | **98** |
| srt-tokio caller → srt-live-transmit listener | AES-128 | 12,973,128 B | **100** |
| srt-tokio listener → srt-live-transmit caller | none | **5,264 B** | – |
| srt-tokio listener → srt-live-transmit caller | AES-128 | **5,264 B** | – |

- As a caller sender, srt-tokio does not recover all losses at 2% loss: ~1% of the packets do not arrive
  (in time). Without loss (loopback) the stream is error-free.
- As a listener sender, srt-tokio sends practically nothing to a libsrt caller: after 4–5 packets all
  packets are dropped as "too late" (`tx_dropped`), **even without loss** on loopback. Cause not
  investigated further (outside task 1.6).

## Known limitations for the input

- **An encrypted libsrt caller without `pbkeylen`** (the default of ffmpeg and srt-live-transmit) cannot
  connect to an encrypted gammity listener: the handshake then reports no key length and
  srt-protocol 0.4 cannot derive it from the keying material. The caller is rejected with the status
  "caller announced no key length (unencrypted, or pbkeylen not set on the caller)". It does work as soon as the
  caller sets `pbkeylen=16|24|32`. The other way round (gammity caller → libsrt listener without `pbkeylen`) works.
  Can be fixed with a small patch in srt-protocol (derive the key length from the KMREQ), or with libsrt.
- **Statistics:** srt-tokio 0.4 publishes no RTT and does not count lost packets (`rx_loss_data` stays 0).
  The input therefore counts NAK reports (`loss_reports`), recovered packets (`retransmitted`) and unrecovered
  ones (`dropped`); `rtt_us` stays 0 as long as the stack provides no RTT.
- On an external panic in its own tasks (`todo!()` on `PeerError`/`CongestionWarning` control packets,
  `unimplemented!()` on unknown SRT control packets), srt-tokio only silences that connection or
  listener; the input sees that as a broken connection or stopped listener and restarts.
- srt-tokio enables the tokio feature `test-util` for the whole build (harmless, but unnecessary).
- No FEC packet filter and no bonding (already in AD-4).

## Conclusion

- **SRT input (task 1.6): srt-tokio is sufficient**, with the two fixes in `gammity-srt`. All ten
  receive scenarios with libsrt (ffmpeg and srt-live-transmit, caller and listener, without encryption and
  with AES-128/192/256) come through at 2% loss without continuity errors; a wrong password gives a
  clear status; reconnecting works (automatically tested in `crates/gammity-input/tests/srt.rs`).
- **SRT output (task 3.2): srt-tokio is not sufficient** as it is now: unrecovered losses as a caller at
  2% loss and an unusable listener sender. According to AD-4 that is a decision for the architect
  before task 3.2: patch/fork srt-tokio, or the libsrt fallback (feature `srt-libsrt`) for the output.
  The `SrtTransport` layer (`crates/gammity-srt`) is prepared for that: the input and output only know
  `SrtOptions`, `connect`, `SrtServer`, `SrtRequest` and `SrtConnection`.

## Where the layer lives

`crates/gammity-srt` (new crate) instead of `gammity-core/src/srt_transport.rs`: the core does no
I/O and is `forbid(unsafe_code)` without network dependencies. The direction becomes
`config <- srt <- input/output`, so input (1.6) and output (3.2) use the same layer.
