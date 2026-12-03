//! Builds the crypto part of mbedTLS from `vendor/mbedtls` with the `cc` crate into
//! `libgammity_mbedcrypto.a` (mbedTLS's own build system is not needed). The configuration
//! is `config/mbedtls/mbedtls_config.h` (crypto only, no TLS, X.509 or PSA code; bignum, GCM and the cipher layer are there for librist's SRP).
//!
//! The build never downloads anything. For musl targets a musl cross C compiler on `PATH`
//! (`<arch>-linux-musl-gcc` or `<arch>-unknown-linux-musl-gcc`) is preferred, the same one
//! `gammity-srt-sys` uses; otherwise the `cc` defaults apply (`CC_<target>` wins).

use std::env;
use std::path::PathBuf;

/// The sources libsrt's haicrypt and librist's PSK encryption and SRP/EAP authentication need
/// (AES, GCM, bignum, CTR-DRBG, entropy, HMAC, PBKDF2, SHA-1/2).
const SOURCES: &[&str] = &[
    "aes",
    "aesce",
    "aesni",
    "bignum",
    "bignum_core",
    "bignum_mod",
    "bignum_mod_raw",
    "cipher",
    "cipher_wrap",
    "constant_time",
    "ctr_drbg",
    "entropy",
    "entropy_poll",
    "gcm",
    "md",
    "pkcs5",
    "platform",
    "platform_util",
    "sha1",
    "sha256",
    "sha512",
];

fn main() {
    let manifest = PathBuf::from(env("CARGO_MANIFEST_DIR"));
    let out = PathBuf::from(env("OUT_DIR"));
    println!("cargo:rerun-if-changed=build.rs");
    println!("cargo:rerun-if-changed=config");
    println!("cargo:rerun-if-changed=vendor");
    println!("cargo:rerun-if-env-changed=CC");
    println!("cargo:rerun-if-env-changed=TARGET_CC");

    let root = manifest.join("vendor/mbedtls");
    // Our configuration shadows include/mbedtls/mbedtls_config.h, so it must come first.
    let include = vec![manifest.join("config"), root.join("include")];
    let mut b = cc::Build::new();
    if let Some(cc) = musl_cc() {
        b.compiler(cc);
    }
    b.includes(&include)
        .include(root.join("library"))
        .opt_level(2)
        .warnings(false)
        .pic(true);
    for name in SOURCES {
        b.file(root.join("library").join(format!("{name}.c")));
    }
    b.compile("gammity_mbedcrypto");

    let joined = env::join_paths(&include).expect("include paths without separators");
    println!("cargo:include={}", joined.to_string_lossy());
    println!("cargo:lib_dir={}", out.display());
    println!(
        "cargo:lib={}",
        out.join("libgammity_mbedcrypto.a").display()
    );
}

fn env(name: &str) -> String {
    env::var(name).unwrap_or_else(|_| panic!("cargo did not set {name}"))
}

/// A musl cross C compiler on `PATH` for musl targets, unless `CC_<target>`/`TARGET_CC` names
/// one.
fn musl_cc() -> Option<PathBuf> {
    let target = env("TARGET");
    if !target.contains("-linux-musl") {
        return None;
    }
    let overridden = [
        format!("CC_{target}"),
        format!("CC_{}", target.replace('-', "_")),
        "TARGET_CC".to_owned(),
    ]
    .iter()
    .any(|v| env::var_os(v).is_some());
    if overridden {
        return None;
    }
    let arch = target.split('-').next().unwrap_or("x86_64");
    let path = env::var_os("PATH")?;
    [
        format!("{arch}-linux-musl-gcc"),
        format!("{arch}-unknown-linux-musl-gcc"),
    ]
    .iter()
    .find_map(|name| {
        env::split_paths(&path)
            .map(|dir| dir.join(name))
            .find(|p| p.is_file())
    })
}
