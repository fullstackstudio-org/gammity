//! The crypto part of mbedTLS (AES, SHA-1/2, HMAC, PBKDF2, CTR-DRBG, entropy), built
//! statically from `vendor/mbedtls` by `build.rs` for the C libraries that need it: libsrt
//! (`gammity-srt-sys`) and librist (`gammity-rist-sys`).
//!
//! The crate has no Rust API. Its build script exports, for the build scripts of the crates
//! that depend on it (`DEP_MBEDCRYPTO_*`):
//!
//! - `INCLUDE`: the include directories, our configuration first (it shadows the upstream
//!   `mbedtls/mbedtls_config.h`), joined like `PATH`;
//! - `LIB_DIR` and `LIB`: the directory and the path of `libgammity_mbedcrypto.a`.
//!
//! A dependent must name this crate in its code (`use gammity_mbedtls_sys as _;`), or rustc
//! leaves the library out of the link.
