# Vendored C sources

Built statically by `../build.rs`; nothing is downloaded during the build. The sources are
unmodified upstream files; only what the build does not use was left out (tests, docs,
programs, TLS/X.509/bignum/PSA code). Used by libsrt (`gammity-srt-sys`) and librist
(`gammity-rist-sys`); moved here from `gammity-srt-sys/vendor` in 0.8.2.

| Directory | Project | Version | Licence | Upstream archive (SHA-256) |
|---|---|---|---|---|
| `mbedtls/` | Mbed TLS (LTS branch) | 3.6.8 | Apache-2.0 (`mbedtls/LICENSE`) | `https://github.com/Mbed-TLS/mbedtls/releases/download/mbedtls-3.6.8/mbedtls-3.6.8.tar.bz2` (`bc54b818e87f49c0b3281dd85d24adaede0e63b4e822e3fbd49c005a38b9595b`) |

## What is kept

`LICENSE`, `README.md`, the headers that the selected sources include (`include/mbedtls`,
`include/psa`, `library/*.h`), and the crypto sources libsrt's haicrypt and librist's PSK
encryption need: `aes`, `aesce`, `aesni`, `constant_time`, `ctr_drbg`, `entropy`,
`entropy_poll`, `md`, `pkcs5`, `platform`, `platform_util`, `sha1`, `sha256`, `sha512`. About
1.8 MB. `include/mbedtls/mbedtls_config.h` is replaced by `../config/mbedtls/mbedtls_config.h`
(crypto only, no TLS), which `build.rs` and the dependent build scripts put first on the
include path, so every user of the library sees the same structure layouts.

## Updating

1. Download the release archive above (new version), check its checksum.
2. Replace the directory, keeping only the files listed above (compile the listed sources
   with `-MM` to see which headers they need).
3. Rebuild and test libsrt and librist (`cargo test -p gammity-srt -p gammity-rist`).
4. Update this table.
