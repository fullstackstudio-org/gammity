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
  PSK mode needs (AES-CTR, PBKDF2-HMAC-SHA256, CTR-DRBG, entropy); SRP later added bignum, GCM
  and the cipher layer (see the SRP section below).
- **Not built**: TUN devices (IP tunnelling over RIST; replaced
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

`scripts/rist-interop.sh` on the Lima test VM (Ubuntu 26.04, aarch64): the gammity RIST layer (the `ristprobe`
example, release build) against `ristsender`/`ristreceiver` 0.2.11 (package `rist-tools`, installed from the Ubuntu
archive for this test) and TSDuck 3.45-4798 (`tsp` rist plugin). The external side runs in its own network namespace
behind a veth pair with netem **2% loss and 10 ms delay in each direction**; recovery buffer 1000 ms, PSK AES-128;
test stream 25 s of H.264 + AAC at about 4 Mbit/s (11.3 MB).

| Direction | gammity | Peer | Profile | PSK | Delivered | CC errors | Recovered / lost | Retransmitted |
|---|---|---|---|---|---|---|---|---|
| receive | listener | ristsender caller | main | yes | 10.01 MB | 0 | 191 / 0 | 196 |
| receive | listener | ristsender caller | main | no | 10.01 MB | 0 | 205 / 0 | 215 |
| receive | listener | ristsender caller | simple | no | 10.01 MB | 0 | 156 / 0 | 165 |
| receive | caller | ristsender listener | main | yes | 10.01 MB | 0 | 161 / 0 | 166 |
| receive | listener | ristsender, wrong passphrase | main | yes | 0 bytes (as expected) | - | - | - |
| receive | listener | `tsp -O rist` caller | main | yes | 10.01 MB | 0 | 143 / 0 | 153 |
| send | caller | ristreceiver listener | main | yes | 11.33 / 11.33 MB | 0 | - / 0 | 203 |
| send | caller | ristreceiver listener | simple | no | 11.29 / 11.33 MB | 0 | - / 0 | 199 |
| send | listener | ristreceiver caller | main | yes | 10.87 / 11.33 MB | 0 | - / 0 | 184 |
| send | caller | `tsp -I rist` listener | main | yes | 11.32 / 11.33 MB | 0 | - / 0 | 200 |

The receive runs stop the external sender after 22 s of the 25 s file (a fixed test window), hence about 10 MB.
The send runs that deliver slightly less than the whole file lose only the first packets before the external
receiver (or its UDP recorder) is up, or the join of the caller; no run had a continuity error after the start.
The advanced profile and multiple peers were tested only gammity to gammity (`tests/loopback.rs`), not against the
external tools.

## SRP authentication and publish access (0.8.2)

SRP/EAP authentication (RIST's TR-06-2 EAP-SRP) is built, and a RIST input can check who
publishes to it. The earlier "SRP not built" decision is lifted; the boundaries of AD-4 hold.

- **Build.** `HAVE_SRP_SUPPORT 1` with librist's mbedTLS backend: `srp.c`, `srp_constants.c`,
  `eap.c` and `eap_v4_crypto.c` are compiled. The shared `gammity-mbedtls-sys` gained
  `MBEDTLS_BIGNUM_C`, `MBEDTLS_GCM_C` and `MBEDTLS_CIPHER_C` (about 0.4 MB of sources, still
  crypto only, still one copy in the binary). The SRP code of librist is used unmodified:
  `src/eap_wrap.c` `#include`s `proto/eap.c` and adds a single accessor,
  `gammity_rist_peer_srp_username`, because librist reports the authenticated user name only
  in a log line and an out-of-band message, not in an API call.
- **Roles.** A listener is the EAP authenticator, a caller the authenticatee. A listener with one
  user uses librist's single-user mode; with several, a lookup callback
  (`rist_enable_eap_srp_2`, `user_verifier_lookup_2_t`) answers from a table built at start-up:
  gammity derives a salted verifier per user with `librist_crypto_srp_create_verifier` (one for
  the legacy and one for the correct hashing) and keeps those, not the passwords. The callback
  hands out `malloc`ed data as librist's API requires. This is the second `unsafe` module of
  `gammity-rist` (`src/srp.rs`), every block with a `// SAFETY:` comment.
- **Publish access.** librist cannot refuse a peer after its handshake, and destroying a
  child peer from outside is not safe. So a receiver can run with an *admission gate*: the data
  of a peer is held back until the access check admitted it, and dropped for good when it
  refused. Peers are identified from librist's authentication handler (address) and its status
  callback (peer and, with SRP, the user name); a simple-profile sender is identified by its
  address. The check itself reuses the SRT/RTMP path: `AccessGate`/`AccessRequest` with the new
  protocol `rist_publish`, the policy being the input's `publish`, else `auth.publish`
  (`allow`, `deny`, `backend`). Consequence, documented in `docs/rist.md`: a refused sender stays
  connected at protocol level but none of its data is delivered, and
  no sender delivers anything before the decision.
- **Older librist.** librist before 0.2.16 (Debian/Ubuntu `rist-tools` 0.2.11, TSDuck 3.45) uses
  an unpadded SRP wire format. Between gammity (0.2.20) and those tools authentication fails
  unless gammity uses librist's `srp-compat=1` mode (the old tools have no option, they always use that format). gammity exposes this as the option `srp_compat`, off by default.
- **Not done.** TUN tunnelling stays out. There is no synchronous address pre-filter at the
  socket (the gate decides after the handshake).

### Tests

- `crates/gammity-rist/tests/loopback.rs`: right and wrong credentials, unknown user, no
  credentials, several users, single-user mode with a PSK, admission for the simple, main and
  advanced profile; `crates/gammity/tests/rist_loopback.rs`: two gammity instances with SRP, a
  password that does not match, and a sender outside the publish allow list.
- Interop on the Lima VM (`scripts/rist-interop.sh`, `ONLY=srp`, `ristsender`/`ristreceiver`
  0.2.11 with gammity in `srp_compat` mode, 2% loss and 10 ms delay each way):

| Direction | gammity | Peer (librist 0.2.11) | Result |
|---|---|---|---|
| receive | listener (`users`) | `ristsender` caller, right password | 10.07 MB delivered, 164 recovered, 0 lost |
| receive | listener (`users`) | `ristsender` caller, wrong password | 0 bytes (as expected) |
| send | listener (`users`) | `ristreceiver` caller | 10.98 of 11.38 MB (the start before the join is lost), 0 continuity errors, 229 retransmitted |
| receive | caller | `ristsender` listener (`--srpfile`) | authenticates, but 0 bytes delivered in the recorded run |
| send | caller | `ristreceiver` listener (`--srpfile`) | authenticates; delivery incomplete and unreliable: 0 bytes in one run, 7.7 of 11.4 MB with continuity errors in another |

  The caller direction towards librist 0.2.11 is **not reliable**: the handshake succeeds
  (`Successfully authenticated`), but the old authenticator then logs `Failed to process EAPOL pkt`
  about every 3 s (librist 0.2.20 restarts the authentication periodically and 0.2.11 cannot follow)
  and loses the stream around those moments; retransmission requests are not served. That is a
  behaviour of the two librist versions against each other, not of gammity's code (the vendored
  sources are unmodified), and the same pairing works between two gammity instances. Against
  librist 0.2.16 or newer no external tool was available to test (the distribution tools are
  0.2.11), so SRP towards current external senders and receivers is **unverified**; between
  gammity instances and with the old tools as callers into a gammity listener it is verified.
