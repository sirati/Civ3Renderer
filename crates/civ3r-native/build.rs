//! Pins newer glibc `libm` CORE-MATH symbol versions (`GLIBC_2.43` / `GLIBC_2.44`)
//! back to `GLIBC_2.2.5` when building the Linux `x86_64` `civ3r_native.so` cdylib
//! so `.deb` and portable Linux bundles built on bleeding-edge NixOS (`glibc 2.44`)
//! load cleanly on Ubuntu 24.04 (`glibc 2.39`) and older distributions.
#![forbid(unsafe_code)]

use std::path::PathBuf;
use std::process::Command;

const LIBM_COMPAT_C: &str = r#"
#define WRAP_F1(name) \
    __asm__(".symver __civ3r_" #name ", " #name "@GLIBC_2.2.5"); \
    extern float __civ3r_##name(float x); \
    float __wrap_##name(float x) { return __civ3r_##name(x); }

#define WRAP_F2(name) \
    __asm__(".symver __civ3r_" #name ", " #name "@GLIBC_2.2.5"); \
    extern float __civ3r_##name(float y, float x); \
    float __wrap_##name(float y, float x) { return __civ3r_##name(y, x); }

#define WRAP_D1(name) \
    __asm__(".symver __civ3r_" #name ", " #name "@GLIBC_2.2.5"); \
    extern double __civ3r_##name(double x); \
    double __wrap_##name(double x) { return __civ3r_##name(x); }

WRAP_F1(acosf)
WRAP_F1(acoshf)
WRAP_F1(asinf)
WRAP_F2(atan2f)
WRAP_F1(coshf)
WRAP_F1(sinhf)
WRAP_D1(cosh)
WRAP_D1(sinh)
"#;

const WRAPPED_FUNCS: &[&str] = &[
    "acosf", "acoshf", "asinf", "atan2f", "coshf", "sinhf", "cosh", "sinh",
];

fn main() {
    println!("cargo:rerun-if-changed=build.rs");

    let target_os = std::env::var("CARGO_CFG_TARGET_OS").unwrap_or_default();
    let target_arch = std::env::var("CARGO_CFG_TARGET_ARCH").unwrap_or_default();
    let target_env = std::env::var("CARGO_CFG_TARGET_ENV").unwrap_or_default();
    if target_os != "linux" || target_arch != "x86_64" || target_env != "gnu" {
        return;
    }

    let out_dir = PathBuf::from(std::env::var_os("OUT_DIR").expect("OUT_DIR set by cargo"));
    let src = out_dir.join("libm_compat.c");
    let obj = out_dir.join("libm_compat.o");
    let lib = out_dir.join("libciv3r_libm_compat.a");

    std::fs::write(&src, LIBM_COMPAT_C).expect("write libm_compat.c");

    let cc = std::env::var("CC").unwrap_or_else(|_| "cc".to_string());
    let status = Command::new(&cc)
        .args(["-O2", "-fPIC", "-c"])
        .arg(&src)
        .arg("-o")
        .arg(&obj)
        .status()
        .unwrap_or_else(|e| panic!("failed to invoke C compiler '{cc}': {e}"));
    assert!(status.success(), "C compiler '{cc}' failed compiling libm_compat.c");

    let ar = std::env::var("AR").unwrap_or_else(|_| "ar".to_string());
    let status = Command::new(&ar)
        .args(["rcs"])
        .arg(&lib)
        .arg(&obj)
        .status()
        .unwrap_or_else(|e| panic!("failed to invoke archiver '{ar}': {e}"));
    assert!(status.success(), "archiver '{ar}' failed building libciv3r_libm_compat.a");

    println!("cargo:rustc-link-search=native={}", out_dir.display());
    println!("cargo:rustc-link-lib=static=civ3r_libm_compat");
    for func in WRAPPED_FUNCS {
        println!("cargo:rustc-cdylib-link-arg=-Wl,--wrap={func}");
    }
}
