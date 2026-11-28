# Vendored C sources

Built statically by `../build.rs`; nothing is downloaded during the build. The sources are
unmodified upstream files; only directories and files that the build does not use were left
out (tests, docs, apps, programs, other platforms' build files, TLS/X.509/bignum code).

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

## Updating

1. Download the release archives above (new versions), check their checksums.
2. Replace the directories, keeping only the files listed under "What is kept" (for
   mbedTLS: compile the listed sources with `-MM` to see which headers they need).
3. Compare `srt/srtcore/srt.h` with `../src/lib.rs` (constants, `SRT_TRACEBSTATS`); the
   layout test (`cargo test -p gammity-srt-sys`) catches structure changes.
4. Update this table and the interop proof (`docs/decisions/srt.md`).
