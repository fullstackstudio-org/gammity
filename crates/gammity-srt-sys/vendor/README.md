# Vendored C sources

Built statically by `../build.rs`; nothing is downloaded during the build. The sources are
upstream files, unmodified except for the patches listed under "Local patches"; only
directories and files that the build does not use were left out (tests, docs, apps, programs,
other platforms' build files, TLS/X.509/bignum code).

| Directory | Project | Version | Licence | Upstream archive (SHA-256) |
|---|---|---|---|---|
| `srt/` | libsrt (Haivision SRT) | 1.5.7 | MPL-2.0 (`srt/LICENSE`) | `https://github.com/Haivision/srt/archive/refs/tags/v1.5.7.tar.gz` (`017cd1e437ef2073a4dd10ddf7b55e86bc3d6ebac0393d13bd22f6a57055d32b`) |
| `mbedtls/` | Mbed TLS (LTS branch) | 3.6.8 | Apache-2.0 (`mbedtls/LICENSE`) | `https://github.com/Mbed-TLS/mbedtls/releases/download/mbedtls-3.6.8/mbedtls-3.6.8.tar.bz2` (`bc54b818e87f49c0b3281dd85d24adaede0e63b4e822e3fbd49c005a38b9595b`) |

## What is kept

- `srt/`: `CMakeLists.txt`, `LICENSE`, `README.md`, `cmake_object_lib_support.c`, `srtcore/`,
  `haicrypt/`, `common/`, and from `scripts/` only the CMake modules and templates the
  top-level `CMakeLists.txt` includes. About 2.5 MB.
- `mbedtls/`: `LICENSE`, `README.md`, the headers that the selected sources include
  (`include/mbedtls`, `include/psa`, `library/*.h`), and the crypto sources haicrypt needs:
  `aes`, `aesce`, `aesni`, `constant_time`, `ctr_drbg`, `entropy`, `entropy_poll`, `md`,
  `pkcs5`, `platform`, `platform_util`, `sha1`, `sha256`, `sha512`. About 1.8 MB.
  `include/mbedtls/mbedtls_config.h` is replaced by `../config/mbedtls/mbedtls_config.h`
  (crypto only, no TLS), which `build.rs` puts first on the include path.

## Local patches

Every patched spot is marked with a `gammity patch` comment (`grep -rn "gammity patch" srt/`).

1. **Idle multiplexer wait** (`srt/srtcore/channel.{h,cpp}`, `srt/srtcore/queue.{h,cpp}`,
   `srt/srtcore/core.cpp`).
   Upstream's receive worker (`CRcvQueue::worker`, one `SRT:RcvQ:w` thread per bound UDP port)
   reads with a blocking `recvmsg()`. The `UNIX` macro that would select the `select()` path in
   `CChannel` is never defined by the build, so on Linux and macOS the socket gets
   `SO_RCVTIMEO` of 100 µs (10 ms on macOS), which the kernel rounds up to one tick. An idle
   worker therefore wakes up hundreds of times per second (measured: about 400-580 per second
   per listener on a 1000 Hz kernel; 92 idle listeners took 0.55 core).
   The patch adds a non-blocking wake-up pipe to `CRcvQueue`. When the multiplexer has no
   connected sockets (`CRcvUList` empty), no new entries and no connecting sockets
   (`CRendezvousQueue` empty), `worker_RetrieveUnit` first waits in `poll()` on the UDP socket
   and the pipe (`CChannel::waitReadable`, at most 1 s as a safety net) and then reads as
   before. `setNewEntry`, `setClosing` and `stop` write to the pipe, and so does
   `CUDT::startConnect` right after it has sent the first handshake request (or when it
   throws before that), so a connect,
   an accepted connection or a shutdown is handled at once. The connect wake-up must come
   from `startConnect` and not from `registerConnector`: between those two points
   `m_tsLastReqTime` is still zero, and a worker woken that early sees an overdue request in
   `CRendezvousQueue::qualifyToHandle` and sends it again at once. The caller then sends two
   inductions and two conclusions, and the listener runs its accept hook twice for one caller
   (`listener_rejects_second_sender_and_wrong_passphrase` in `gammity-input` counted one
   rejection twice in about 1 run in 5). Upstream's worker only checks after its next receive
   timeout, so it rarely hits that window. With connected or
   connecting sockets the upstream path runs unchanged, so ACK/NAK/keepalive/retransmission
   timing is not affected. Costs two file descriptors per multiplexer; if the pipe cannot be
   created the worker keeps the upstream behaviour. Windows is untouched.
   Re-apply after an update unless upstream has fixed the idle wake-ups; the test
   `crates/gammity-srt/tests/idle_listener.rs` (Linux) catches a regression of the idle
   wait, and the `gammity-input` test above (run in a loop) catches a duplicate handshake.

## Updating

1. Download the release archives above (new versions), check their checksums.
2. Replace the directories, keeping only the files listed under "What is kept" (for
   mbedTLS: compile the listed sources with `-MM` to see which headers they need).
3. Compare `srt/srtcore/srt.h` with `../src/lib.rs` (constants, `SRT_TRACEBSTATS`); the
   layout test (`cargo test -p gammity-srt-sys`) catches structure changes.
4. Re-apply the local patches above (or drop the ones upstream made unnecessary).
5. Update this table and the interop proof (`docs/decisions/srt.md`).
