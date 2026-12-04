# SRT: interop proof of srt-tokio against libsrt (AD-4, task 1.6)

Status: **receiving (SRT input) passed**, **sending (SRT output, task 3.2) did not pass**.
Date: 2026-11-27.

> **Superseded (2026-11-28):** gammity now uses libsrt for input and output. See the section
> "Revised: libsrt" at the end. The sections up to there describe the srt-tokio proof and
> are kept as history; the reproduction commands in them refer to the old probe.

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

`crates/gammity-srt` (a new crate) instead of `gammity-core/src/srt_transport.rs`: the core does no
I/O and is `forbid(unsafe_code)` without network dependencies. The dependency direction becomes
`config <- srt <- input/output`, so the input (1.6) and the output (3.2) use the same layer.

## Revised: libsrt (2026-11-28)

Decision (AD-4, revised): libsrt for input **and** output, built statically from vendored
sources; srt-tokio and srt-protocol are removed from the workspace.

### Build

- `crates/gammity-srt-sys`: hand-written minimal FFI (no bindgen, no libclang) plus
  `build.rs`. Vendored: libsrt **1.5.7** (MPL-2.0, `vendor/srt`, ~2.5 MB) and the crypto
  part of mbedTLS **3.6.8 LTS** (Apache-2.0, `vendor/mbedtls`, ~1.8 MB: AES/AES-NI, SHA-1/2,
  HMAC, PBKDF2, CTR-DRBG, entropy; no TLS/X.509/PSA). Versions, checksums and what was left
  out: `crates/gammity-srt-sys/vendor/README.md`. The build never downloads.
- mbedTLS is compiled with the `cc` crate against a minimal configuration
  (`config/mbedtls/mbedtls_config.h`); libsrt with CMake (`srt_static` only,
  `USE_ENCLIB=mbedtls`, `ENABLE_APPS=OFF`, `ENABLE_SHARED=OFF`, always a Release build).
- glibc builds link the system libstdc++ dynamically (like glibc itself). The musl release
  build links `libstdc++.a` from a musl C++ cross toolchain
  (`x86_64-linux-musl-g++` / `x86_64-unknown-linux-musl-g++`; CI installs
  `cross-tools/musl-cross` 20261001, pinned by SHA-256), so the binary stays fully static:
  `ldd` says "not a dynamic executable". musl-tools alone is not enough (it has no C++).
- A unit test compares the Rust `SRT_TRACEBSTATS` layout and constants with the C headers.
- Feature `srt-system` (on `gammity-srt`/`gammity-srt-sys`) links the system libsrt through
  pkg-config instead (faster local builds).
- macOS: `cargo check` works without cmake (the vendored build is skipped with a warning);
  linking there needs cmake (or `srt-system`). Linux is the only target.

### Transport layer

`crates/gammity-srt` keeps its API (`SrtOptions`, `connect`, `SrtServer`, `SrtRequest`,
`SrtConnection`) with small changes: `SrtServer::bind` takes a `max_peers` limit,
`SrtConnection::send` is synchronous and never waits (`Sent::Queued` / `Sent::Dropped`),
`RejectKind::NoKeyLength` is gone, `SrtLinkStats` gained bandwidth and rates.

- One dedicated thread waits in `srt_epoll_uwait`; it wakes tokio tasks (edge-triggered
  `IN`, `ERR`), completes non-blocking connects and accepts callers. Data moves directly
  between tokio tasks and libsrt with non-blocking calls, so libsrt's own bounded buffers are
  the queues (no per-packet channel hop, one copy into a 64 KiB receive slab per message).
  `recv` is cancel-safe; when the peer closes, the rest of the latency buffer is still read
  out (up to 2 s).
- The listener refuses callers beyond `max_peers` in libsrt's listen callback with reject
  code 1402 (overload). Handshakes that fail after the callback (wrong passphrase,
  encryption mismatch) are reported to the driver as refused requests; the reason comes
  from libsrt's log line for the rejected socket (the socket itself is gone by then).
- Listeners never set `pbkeylen`: an encrypted libsrt caller **without** `pbkeylen`
  (ffmpeg and srt-live-transmit defaults) now connects. Encryption is enforced.
- Statistics from `srt_bstats`: RTT, loss, retransmissions, too-late drops, decrypt
  errors, bandwidth estimate, rates. The input now reports real RTT and loss.

### SRT output

`crates/gammity-output/src/srt.rs`: caller (reconnect with backoff) and listener (up to
`max_clients`; each caller is a session with its address and stream id as "user agent").
One chunk (<= 1316 bytes) per SRT message; a full send buffer drops the chunk for that peer
and counts it; 3 lag episodes in 10 s or a full buffer for 5 s disconnects the peer with
`slow_consumer`; a peer that stops answering is dropped by libsrt after the 5 s idle timeout
without slowing the others (tested). `SrtOutput` has no stream-id allow-list, so none is
implemented.

### Interop results (libsrt backend)

Same setup as above (network namespace, veth, netem **2% loss + 10 ms each way**, 25 s
H.264/AAC test stream of 13.2 MB, ffmpeg 8.0.1 and srt-live-transmit 1.5.4 on Ubuntu 26.04),
now in both directions. The probe (`srtprobe` example) uses the gammity transport layer.

```sh
cargo build --release -p gammity-srt --example srtprobe
scripts/srt-interop-proof.sh target/release/examples/srtprobe 2 10 200   # loss% delay_ms latency_ms
```

"RX" = gammity receives (SRT input), "TX" = gammity sends (SRT output). Continuity is
checked with `tsp -P continuity` on raw receivers; ffmpeg receivers re-mux (rewriting the
continuity counters), so for them the count is ffmpeg's own demuxer errors on its input.

| Dir | Scenario | Passphrase | Caller pbkeylen | 200 ms: received | 200 ms: CC (ffmpeg: input errors) ¹ | 200 ms: lost / retransmitted / dropped | 400 ms: CC (ffmpeg: input errors) | 400 ms: dropped |
|---|---|---|---|---|---|---|---|---|
| RX | srt-live-transmit caller -> gammity listener | none | default | 13 162 240 / 13 167 708 | 0 | 182 / 217 / 0 | 0 | 0 |
| RX | srt-live-transmit caller -> gammity listener | AES | 16 | 13 045 760 / 13 167 708 | 0 | 172 / 202 / 0 | 0 | 0 |
| RX | srt-live-transmit caller -> gammity listener | AES | 32 | 13 162 240 / 13 167 708 | 0 | 184 / 225 / 0 | 0 | 0 |
| RX | srt-live-transmit caller -> gammity listener | AES | default | 13 162 240 / 13 167 708 | 0 | 164 / 193 / 0 | 0 | 0 |
| RX | gammity caller -> srt-live-transmit listener | none | default | 12 655 552 / 13 167 708 | 0 | 165 / 190 / 1 | 0 | 0 |
| RX | gammity caller -> srt-live-transmit listener | AES | 16 | 12 642 448 / 13 167 708 | 0 | 165 / 188 / 0 | 0 | 0 |
| RX | gammity caller -> srt-live-transmit listener | AES | 24 | 12 642 448 / 13 167 708 | 0 | 197 / 225 / 0 | 0 | 0 |
| RX | ffmpeg caller -> gammity listener | none | default | 13 141 200 / 13 167 708 | 0 | 192 / 222 / 0 | 0 | 0 |
| RX | ffmpeg caller -> gammity listener | AES | 16 | 13 144 960 / 13 167 708 | **1** | 194 / 220 / 1 | 0 | 0 |
| RX | ffmpeg caller -> gammity listener | AES | default | 13 138 568 / 13 167 708 | 0 | 193 / 236 / 0 | 0 | 0 |
| RX | gammity caller -> ffmpeg listener | none | default | 13 147 592 / 13 167 708 | 0 | 200 / 259 / 0 | 0 | 0 |
| RX | gammity caller -> ffmpeg listener | AES | 16 | 13 124 092 / 13 167 708 | **1** | 224 / 272 / 1 | 0 | 0 |
| TX | gammity caller -> srt-live-transmit listener | none | default | 13 167 708 / 13 167 708 | 0 | 385 / 245 / 0 | 0 | 0 |
| TX | gammity caller -> srt-live-transmit listener | AES | 16 | 13 167 708 / 13 167 708 | 0 | 292 / 179 / 0 | 0 | 0 |
| TX | gammity listener -> srt-live-transmit caller | none | default | 13 167 708 / 13 167 708 | 0 | 394 / 237 / 0 | 0 | 0 |
| TX | gammity listener -> srt-live-transmit caller | AES | 16 | 13 166 392 / 13 167 708 | **1** | 425 / 255 / 0 | 0 | 0 |
| TX | gammity listener -> srt-live-transmit caller | AES | default | 13 167 708 / 13 167 708 | 0 | 383 / 226 / 0 | 0 | 0 |
| TX | gammity caller -> ffmpeg listener | none | default | 13 167 708 (remuxed) | 0 | 397 / 235 / 0 | 0 | 0 |
| TX | gammity caller -> ffmpeg listener | AES | 16 | 13 166 580 (remuxed) | **2** | 425 / 247 / 0 | 0 | 0 |
| TX | gammity listener -> ffmpeg caller | none | default | 13 166 392 (remuxed) | **2** | 328 / 193 / 0 | no data ² | 1634 |
| TX | gammity listener -> ffmpeg caller | AES | default | 13 167 708 (remuxed) | 0 | 385 / 237 / 0 | 0 | 0 |

Out of 13.2 MB per run (the test file differs slightly per run). "lost" is what libsrt
detected as lost (receiver) or what the peer reported lost (sender; it counts repeated
reports); "dropped" are packets libsrt gave up on (receiver: too late; sender: too late to
send). Received sizes below the total: srt-live-transmit as listener drops its input until a
caller connects (the start is missing, not the middle), and closing peers cut the tail.

¹ The residual errors at 200 ms are single **too-late drops by the receiving libsrt**
(`RCV-DROPPED 1 packet(s)` in the srt-live-transmit/ffmpeg log for TX; `rx_dropped=1` in our
stats for RX): a packet whose retransmissions were also lost did not make it within the
latency. The sender never dropped (`tx_dropped=0`). With 400 ms latency (20 x RTT) every
scenario that connected has 0 errors. This is libsrt's behaviour on both sides, not ours:
at 2% loss each way, use a latency of at least ~300-400 ms for loss-free delivery.

² One TX run at 400 ms did not connect: the libsrt caller (ffmpeg) lost the listener's
handshake response, kept re-requesting the handshake ("received DATA while HANDSHAKE
expected") while the listener already sent data, and gave up; our listener dropped the
half-open peer after the idle timeout. It is a handshake race inside libsrt under loss, seen
once in 63 connections; the same scenario connected in the 200 ms run.

Loss-free baseline (veth, 0% loss, 0 ms, 200 ms latency): all 21 scenarios connected and arrived with 0 continuity errors (17 raw receivers) and 0 ffmpeg input errors (4 ffmpeg receivers).

Wrong passphrase (both runs): a srt-live-transmit caller with a wrong passphrase is refused
by our listener with reason "wrong passphrase" (reported per attempt; it retries), and our
caller to a srt-live-transmit listener fails within ~55 ms with "SRT connection rejected:
wrong passphrase".

Loopback interop in the automated tests (Linux VM): `crates/gammity-input/tests/srt.rs`
(ffmpeg and srt-live-transmit as caller and listener, encrypted, ffmpeg caller without
`pbkeylen`, wrong passphrase, 2% loss relay), `crates/gammity-output/tests/srt.rs` (several
callers as sessions, max_clients refusal, stalled caller dropped without slowing the other,
caller reconnect, `ffprobe srt://` in both modes with passphrase) and the e2e scenarios
`tests/e2e/tests/external_peers.rs` (ffmpeg/srt-live-transmit into the SRT input, UDP ->
SRT output listener -> ffmpeg caller, file -> SRT output caller -> ffmpeg listener).

### Conclusion

- libsrt fixes everything that failed with srt-tokio: sending works as caller and as
  listener, an encrypted caller without `pbkeylen` connects, and the statistics include RTT
  and loss. No panics from the protocol stack (libsrt reports errors).
- Under 2% loss + 10 ms each way, all scenarios recover the losses; the only residual
  errors are single too-late drops at 200 ms latency by the *receiving* libsrt, which
  disappear at 400 ms. The SRT input and output are ready for task 3.2.
- Cost: C/C++ sources in the tree (~4.3 MB) and a C++ toolchain in the build (cmake, g++;
  a musl C++ cross compiler for the static release binary).

## Amendment: librist (0.8.2)

AD-4 was amended to allow librist as a further vendored C dependency for RIST, and the
vendored mbedTLS moved into its own crate (`gammity-mbedtls-sys`) that libsrt and librist share.
See [rist.md](rist.md).
