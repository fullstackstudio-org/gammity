# RIST: librist as a vendored C dependency (AD-4 amendment, 0.8.2)

## Decision

AD-4 allows exactly these C dependencies: mimalloc and the vendored libsrt + mbedTLS, built
statically. **Amendment (Sebas, 2026-12-03): librist (VideoLAN, BSD-2-Clause, plain C) is
allowed as a further vendored C dependency** for the `rist` input and output. The conditions
of AD-4 hold for it as well:

- vendored source at a pinned release, licence file and checksum recorded
  (`crates/gammity-rist-sys/vendor/README.md`); the build never downloads anything;
- built statically into the binary, no runtime dependency, no OpenSSL; the musl release
  binary stays fully static;
- `unsafe` only in `gammity-rist-sys` (declarations) and in one module of `gammity-rist`
  (`src/ctx.rs`), with a `// SAFETY:` comment per block.

No other RIST implementation was considered: there is no maintained Rust one, and librist is
the reference implementation the other vendors test against (ristsender/ristreceiver, VLC,
ffmpeg, GStreamer, TSDuck all use it).

## Build

- New crate `gammity-rist-sys`: hand-written minimal FFI (no bindgen) plus `build.rs`, which
  compiles librist 0.2.20 with the **`cc` crate** (meson is not used). The headers meson would
  generate (`config.h`, `vcs_version.h`, `librist/version.h`, `librist/librist_config.h`) are
  written by `build.rs`. LZ4 and cJSON are the copies bundled with librist. A layout test
  compares the Rust structures (`rist_data_block`, `rist_logging_settings`, the head of
  `rist_stats`) and constants with the C headers.
- **Crypto: the already vendored mbedTLS.** It moved from `gammity-srt-sys/vendor` into a new
  crate `gammity-mbedtls-sys` (`links = "mbedcrypto"`), which compiles it once and exports its
  include path and library (`DEP_MBEDCRYPTO_*`) to both libsrt and librist, so both see the same
  `mbedtls_config.h` and the binary has one copy. Its configuration already had what librist's
  PSK mode needs (AES-CTR, PBKDF2-HMAC-SHA256, CTR-DRBG, entropy); nothing was added.
- **Not built**: SRP/EAP authentication (`HAVE_SRP_SUPPORT 0`; it needs mbedTLS bignum and GCM,
  which the shared configuration leaves out), TUN devices (IP tunnelling over RIST; replaced
  by a stub, `src/tun_stub.c`, because `tun_linux.c` needs kernel headers that musl
  toolchains such as Ubuntu's `musl-tools` lack), libmicrohttpd/Prometheus export, the tools.
- Targets: Linux glibc and musl (x86_64 and aarch64; built and tested for
  `aarch64-unknown-linux-musl` with `aarch64-linux-musl-gcc`, x86_64 musl in the CI musl job
  with the cross-tools toolchain), and macOS for development. librist is plain C, so unlike
  libsrt it needs no C++ runtime and no cmake.

## Transport layer

`crates/gammity-rist`: `RistOptions` (profile, peers, recovery buffer, PSK, bandwidth,
CNAME), `RistReceiver` and `RistSender`, and `options_from_link` from the config.

- librist runs its own threads. A receiver registers the read end of a non-blocking pipe
  with tokio (`AsyncFd`) and gives librist the write end
  (`rist_receiver_data_notify_fd_set`); librist writes a byte whenever it released data, and
  the task takes everything that is ready with `rist_receiver_data_read2(…, 0)`. No thread of
  ours blocks, and a batch is one copy into a 64 KiB slab.
- A sender writes each bus chunk (up to 1316 bytes) with `rist_sender_data_write`, which
  copies and never waits.
- Peers are configured through librist's own URL parser (`rist_parse_address2`), so the large
  versioned `rist_peer_config` structure is not mirrored in Rust. librist does not decode
  escapes in URL options, so `&` is refused in a passphrase.
- Statistics come once a second from librist's statistics callback as JSON (per interval);
  they are summed into the input's or output's `TransportStats` (core), which the API shows
  as `transport` and `/metrics` as `gammity_{input,output}_link_*`.
- `rist_destroy` joins librist's threads, so contexts are closed on a blocking thread.
- librist logs go to the log target `gammity::rist`, one level lower than librist rates them.

## Tests

- `crates/gammity-rist/tests/loopback.rs`: sender to receiver through a UDP proxy that drops
  every 25th to 40th data packet: every payload arrives in order with `lost == 0`, for the
  main profile, the simple profile (RTP and RTCP ports proxied), the advanced profile with a
  listening sender, PSK encryption (and a wrong or missing passphrase delivers nothing), and
  two redundant paths of which one loses 1 in 5.
- `crates/gammity/tests/rist_loopback.rs`: gammity to gammity through the whole server
  (`rist` output, lossy proxy, `rist` input, PSK): no continuity errors after the join, the
  status and `/metrics` show the recovered and retransmitted packets, the passphrase is in
  neither the API nor the log.
- Interop on the Linux test VM: see below.

## Interop results

See the section below, filled in from the runs on the Lima VM (Ubuntu 26.04, aarch64,
`rist-tools` 0.2.11 from Ubuntu, TSDuck `tsp`).
