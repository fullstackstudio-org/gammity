# Vendored C sources

Built statically by `../build.rs` with the `cc` crate (librist's meson build is not used);
nothing is downloaded during the build. The sources are unmodified upstream files; only
what the build does not use was left out.

| Directory | Project | Version | Licence | Upstream archive (SHA-256) |
|---|---|---|---|---|
| `librist/` | librist (VideoLAN) | 0.2.20 (API 4.13.0) | BSD-2-Clause (`librist/COPYING`); bundled LZ4 BSD-2-Clause, cJSON MIT (file headers) | `https://code.videolan.org/rist/librist/-/archive/v0.2.20/librist-v0.2.20.tar.gz` (`9e40eeb87f014790531ad41326cc271b930a65962e4b15231b301fc59b29fe31`) |

## What is kept

- `COPYING`, `README.md`.
- `include/librist/*.h` and the templates `version.h.in`, `config.h.in`,
  `include/vcs_version.h.in`, `include/common/attributes.h`. The generated headers
  (`config.h`, `vcs_version.h`, `librist/version.h`, `librist/librist_config.h`) are written by
  `build.rs` into `OUT_DIR`.
- `src/` without `tun_win.c`, `tun_emscripten.c`, `tun_linux.c` and `tun_darwin.c`: gammity
  does not tunnel IP over RIST, and `../src/tun_stub.c` provides the TUN functions (they fail
  with `ENOTSUP`). The SRP/EAP sources (`src/crypto/srp*.c`, `eap*.c`, `src/proto/eap.c`) are
  built (`HAVE_SRP_SUPPORT 1`, on the shared mbedTLS, which has bignum, GCM and the cipher layer for it).
  `../src/eap_wrap.c` includes `proto/eap.c` unmodified and adds one accessor for the user name a
  peer authenticated with.
- `contrib/`: `stdio-shim`, `time-shim`, `pthread-shim`, `socket-shim.h`, `endian-shim.h`,
  `sha256.h` (included, not compiled), `lz4/lz4.{c,h}`, `contrib_cJSON/cjson/cJSON.{c,h}`.
  Not kept: librist's own AES/SHA-256/PBKDF2 (mbedTLS is used), the bundled mbedTLS copy,
  Linux AF_ALG crypto, getopt, the Windows poll shim, LZ4 frame/HC, xxhash.
- Not kept: `tools/`, `test/`, `docs/`, `common/`, `compat/`, the meson files.

About 1.3 MB.

## Crypto

`HAVE_MBEDTLS 1`: PSK encryption (AES-CTR, PBKDF2-HMAC-SHA256) and the random numbers use the
mbedTLS of `gammity-mbedtls-sys` (`DEP_MBEDCRYPTO_INCLUDE`), whose configuration already
enables what librist needs.

## Updating

1. Download the release archive above (new tag), check its checksum.
2. Replace the directory, keeping only the files listed under "What is kept"; compare the
   source list in `meson.build` with `SOURCES` in `../build.rs`, and the `config.h` values
   meson would set with `write_generated` (new `HAVE_*` macros).
3. Compare `include/librist/headers.h`, `logging.h` and `stats.h` with `../src/lib.rs`; the
   layout test (`cargo test -p gammity-rist-sys`) catches structure changes. Check the stats
   JSON keys used in `crates/gammity-rist/src/lib.rs` (`apply_report`).
4. Run `cargo test -p gammity-rist` and the interop tests of `docs/decisions/rist.md`.
5. Update this table, `VERSION` in `../build.rs` and the version test in `../src/lib.rs`.
