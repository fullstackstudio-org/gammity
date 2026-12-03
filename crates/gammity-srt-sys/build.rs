//! Builds libsrt and the part of mbedTLS it needs from the vendored sources, statically.
//!
//! - mbedTLS (crypto only, configured by `config/mbedtls/mbedtls_config.h`) is compiled with
//!   the `cc` crate into `libgammity_mbedcrypto.a`; its own build system is not needed.
//! - libsrt is configured and built with CMake (`srt_static` target only: no apps, no shared
//!   library, no install step), with `USE_ENCLIB=mbedtls` pointing at that library.
//! - A small C file (`src/layout.c`) is compiled against the same headers so that a test can
//!   compare the C structure layout with the hand-written Rust definitions.
//!
//! The build never downloads anything. With the feature `srt-system` the system libsrt is
//! linked through pkg-config instead.
//!
//! C++ runtime: glibc Linux links the shared libstdc++; musl targets link `libstdc++.a` from
//! a musl cross toolchain (`x86_64-linux-musl-g++` or `x86_64-unknown-linux-musl-g++`, or
//! whatever `CXX_<target>` names), so the release binary stays fully static; macOS links
//! libc++. On targets other than Linux the vendored build is skipped when `cmake` is not
//! installed, so that `cargo check` keeps working on a macOS editor machine (linking then
//! needs `cmake` or the `srt-system` feature).

use std::env;
use std::path::{Path, PathBuf};
use std::process::Command;

/// The mbedTLS sources libsrt's haicrypt needs (AES, CTR-DRBG, entropy, HMAC, PBKDF2).
const MBEDTLS_SOURCES: &[&str] = &[
    "aes",
    "aesce",
    "aesni",
    "constant_time",
    "ctr_drbg",
    "entropy",
    "entropy_poll",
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
    println!("cargo:rerun-if-changed=build.rs");
    println!("cargo:rerun-if-changed=config");
    println!("cargo:rerun-if-changed=src/layout.c");
    println!("cargo:rerun-if-changed=vendor");
    for var in ["CXX", "CC", "TARGET_CXX", "TARGET_CC", "CMAKE"] {
        println!("cargo:rerun-if-env-changed={var}");
    }

    if env::var_os("CARGO_FEATURE_SRT_SYSTEM").is_some() {
        link_system();
        return;
    }

    let target_os = env("CARGO_CFG_TARGET_OS");
    if target_os != "linux" && !have_cmake() {
        println!(
            "cargo:warning=gammity-srt-sys: cmake not found, libsrt is not built for {target_os}; \
             `cargo check` works, linking needs cmake (or the `srt-system` feature)"
        );
        return;
    }

    let out = PathBuf::from(env("OUT_DIR"));
    let toolchain = Toolchain::detect();
    let mbedtls = build_mbedtls(&manifest, &out, &toolchain);
    let srt_build = build_srt(&manifest, &mbedtls, &toolchain);

    println!("cargo:rustc-link-search=native={}", srt_build.display());
    println!("cargo:rustc-link-lib=static=srt");
    println!(
        "cargo:rustc-link-search=native={}",
        mbedtls.lib_dir.display()
    );
    println!("cargo:rustc-link-lib=static=gammity_mbedcrypto");
    link_cxx_runtime(&target_os, &toolchain);

    let include = [manifest.join("vendor/srt/srtcore"), srt_build];
    build_layout_check(&include, &toolchain);
}

fn env(name: &str) -> String {
    env::var(name).unwrap_or_else(|_| panic!("cargo did not set {name}"))
}

fn have_cmake() -> bool {
    let cmake = env::var("CMAKE").unwrap_or_else(|_| "cmake".to_owned());
    Command::new(cmake)
        .arg("--version")
        .output()
        .is_ok_and(|o| o.status.success())
}

/// Explicit C/C++ compilers for targets where the `cc` defaults do not work (musl).
struct Toolchain {
    cc: Option<PathBuf>,
    cxx: Option<PathBuf>,
}

impl Toolchain {
    fn detect() -> Self {
        let target = env("TARGET");
        if !target.contains("-linux-musl") || cxx_override(&target).is_some() {
            return Self {
                cc: None,
                cxx: None,
            };
        }
        let arch = target.split('-').next().unwrap_or("x86_64");
        for prefix in [
            format!("{arch}-linux-musl"),
            format!("{arch}-unknown-linux-musl"),
        ] {
            let cxx = format!("{prefix}-g++");
            if let Some(path) = find_in_path(&cxx) {
                let cc = find_in_path(&format!("{prefix}-gcc"));
                return Self {
                    cc,
                    cxx: Some(path),
                };
            }
        }
        panic!(
            "building libsrt for {target} needs a musl C++ cross compiler ({arch}-linux-musl-g++ \
             or {arch}-unknown-linux-musl-g++ on PATH, for example from \
             https://github.com/cross-tools/musl-cross), or set CXX_{} and CC_{}",
            target.replace('-', "_"),
            target.replace('-', "_")
        );
    }

    fn cc_build(&self, cpp: bool) -> cc::Build {
        let mut b = cc::Build::new();
        b.cpp(cpp);
        let compiler = if cpp { &self.cxx } else { &self.cc };
        if let Some(c) = compiler {
            b.compiler(c);
        }
        b
    }

    /// The C++ compiler `cc` would use for this target.
    fn cxx_path(&self) -> PathBuf {
        self.cc_build(true).get_compiler().path().to_path_buf()
    }
}

fn cxx_override(target: &str) -> Option<String> {
    [
        format!("CXX_{target}"),
        format!("CXX_{}", target.replace('-', "_")),
        "TARGET_CXX".to_owned(),
    ]
    .iter()
    .find_map(|v| env::var(v).ok())
}

fn find_in_path(program: &str) -> Option<PathBuf> {
    let path = env::var_os("PATH")?;
    env::split_paths(&path)
        .map(|dir| dir.join(program))
        .find(|p| p.is_file())
}

struct Mbedtls {
    lib_dir: PathBuf,
    lib: PathBuf,
    include: Vec<PathBuf>,
}

fn build_mbedtls(manifest: &Path, out: &Path, tc: &Toolchain) -> Mbedtls {
    let root = manifest.join("vendor/mbedtls");
    // Our configuration shadows include/mbedtls/mbedtls_config.h, so it must come first.
    let include = vec![manifest.join("config"), root.join("include")];
    let mut b = tc.cc_build(false);
    b.includes(&include)
        .include(root.join("library"))
        .opt_level(2)
        .warnings(false)
        .pic(true);
    for name in MBEDTLS_SOURCES {
        b.file(root.join("library").join(format!("{name}.c")));
    }
    b.compile("gammity_mbedcrypto");
    Mbedtls {
        lib_dir: out.to_path_buf(),
        lib: out.join("libgammity_mbedcrypto.a"),
        include,
    }
}

/// Configures and builds the `srt_static` target; returns the build directory, which holds
/// `libsrt.a` and the generated `version.h`.
fn build_srt(manifest: &Path, mbedtls: &Mbedtls, tc: &Toolchain) -> PathBuf {
    let include = mbedtls
        .include
        .iter()
        .map(|p| p.display().to_string())
        .collect::<Vec<_>>()
        .join(";");
    let mut cfg = cmake::Config::new(manifest.join("vendor/srt"));
    if let Some(cc) = &tc.cc {
        cfg.define("CMAKE_C_COMPILER", cc);
    }
    if let Some(cxx) = &tc.cxx {
        cfg.define("CMAKE_CXX_COMPILER", cxx);
    }
    // Always an optimised build: a Debug CMake build of libsrt turns on heavy logging.
    cfg.profile("Release")
        .define("ENABLE_APPS", "OFF")
        .define("ENABLE_SHARED", "OFF")
        .define("ENABLE_STATIC", "ON")
        .define("ENABLE_ENCRYPTION", "ON")
        .define("USE_ENCLIB", "mbedtls")
        .define("SSL_INCLUDE_DIRS", include)
        .define("SSL_LIBRARY_DIRS", &mbedtls.lib_dir)
        .define("SSL_LIBRARIES", &mbedtls.lib)
        .define("ENABLE_LOGGING", "ON")
        .define("ENABLE_HEAVY_LOGGING", "OFF")
        // Socket groups (bonding): broadcast and main/backup over several paths.
        .define("ENABLE_BONDING", "ON")
        .define("ENABLE_UNITTESTS", "OFF")
        .define("ENABLE_TESTING", "OFF")
        .define("ENABLE_EXAMPLES", "OFF")
        .define("ENABLE_CXX_DEPS", "OFF")
        .define("ENABLE_SHOW_PROJECT_CONFIG", "OFF")
        .define("USE_OPENSSL_PC", "OFF")
        .define("CMAKE_POSITION_INDEPENDENT_CODE", "ON")
        .define("CMAKE_INSTALL_LIBDIR", "lib")
        .build_target("srt_static");
    cfg.build().join("build")
}

fn link_cxx_runtime(target_os: &str, tc: &Toolchain) {
    let target = env("TARGET");
    if target_os == "macos" || target_os == "ios" {
        println!("cargo:rustc-link-lib=dylib=c++");
    } else if target.contains("-musl") {
        // Static libstdc++ of the musl toolchain; the rest (libc, unwinder) comes from Rust's
        // self-contained musl runtime.
        let cxx = tc.cxx_path();
        let out = Command::new(&cxx)
            .arg("-print-file-name=libstdc++.a")
            .output()
            .unwrap_or_else(|e| panic!("cannot run {}: {e}", cxx.display()));
        let path = PathBuf::from(String::from_utf8_lossy(&out.stdout).trim());
        let Some(dir) = path
            .parent()
            .filter(|_| path.is_absolute() && path.is_file())
        else {
            panic!("{} does not know libstdc++.a", cxx.display());
        };
        println!("cargo:rustc-link-search=native={}", dir.display());
        println!("cargo:rustc-link-lib=static=stdc++");
    } else {
        println!("cargo:rustc-link-lib=dylib=stdc++");
    }
}

fn link_system() {
    let lib = pkg_config::Config::new()
        .atleast_version("1.5.0")
        .probe("srt")
        .unwrap_or_else(|e| panic!("feature `srt-system`: libsrt not found by pkg-config: {e}"));
    build_layout_check(
        &lib.include_paths,
        &Toolchain {
            cc: None,
            cxx: None,
        },
    );
}

fn build_layout_check(include: &[PathBuf], tc: &Toolchain) {
    tc.cc_build(false)
        .includes(include)
        .file("src/layout.c")
        .warnings(false)
        .compile("gammity_srt_layout");
}
