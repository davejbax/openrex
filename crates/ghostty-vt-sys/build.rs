//! Links libghostty-vt statically.
//!
//! The library is built from source with Zig by `scripts/build-libghostty.sh`
//! (or `.ps1` on Windows), which installs it under
//! `third_party/libghostty-vt/<rust target>/`. Point `GHOSTTY_VT_DIR` at
//! another install prefix (with `lib/` and `include/`) to use a different
//! build.

use std::env;
use std::path::{Path, PathBuf};

fn main() {
    println!("cargo:rerun-if-env-changed=GHOSTTY_VT_DIR");
    let target = env::var("TARGET").unwrap();
    let manifest = PathBuf::from(env::var("CARGO_MANIFEST_DIR").unwrap());
    let workspace = manifest.parent().unwrap().parent().unwrap();

    let prefix = match env::var_os("GHOSTTY_VT_DIR") {
        Some(d) => PathBuf::from(d),
        None => workspace.join("third_party").join("libghostty-vt").join(&target),
    };
    let libdir = prefix.join("lib");
    println!("cargo:rerun-if-changed={}", libdir.display());

    let Some(lib) = find_static_lib(&libdir) else {
        panic!(
            "\n\nlibghostty-vt for {target} wasn't found in {}.\n\
             Build it with Zig first:\n\n    scripts/build-libghostty.sh {target}\n\n\
             (or scripts\\build-libghostty.ps1 on Windows), or set GHOSTTY_VT_DIR\n\
             to an install prefix that has lib/ and include/.\n\n",
            libdir.display()
        );
    };
    println!("cargo:rerun-if-changed={}", lib.display());
    // Copy the archive under the one name this target's linker looks for
    // (`libghostty-vt.a` for GNU-style linkers, `ghostty-vt.lib` for MSVC),
    // whatever the build called it.
    let out = PathBuf::from(env::var("OUT_DIR").unwrap());
    let msvc = env::var("CARGO_CFG_TARGET_ENV").as_deref() == Ok("msvc");
    let linked = out.join(if msvc { "ghostty-vt.lib" } else { "libghostty-vt.a" });
    std::fs::copy(&lib, &linked).expect("copying libghostty-vt into OUT_DIR");
    println!("cargo:rustc-link-search=native={}", out.display());
    println!("cargo:rustc-link-lib=static=ghostty-vt");
    println!("cargo:include={}", prefix.join("include").display());

    if target.contains("windows") {
        // libghostty-vt's Zig standard library code calls into these.
        for l in ["ntdll", "kernel32", "advapi32", "ws2_32"] {
            println!("cargo:rustc-link-lib=dylib={l}");
        }
    } else if target.contains("apple") {
        println!("cargo:rustc-link-lib=dylib=c");
    }
}

/// Prefer the "fat" archive, which bundles the SIMD dependencies. On
/// Windows, `ghostty-vt.lib` is the DLL's import library, so it's not used.
fn find_static_lib(libdir: &Path) -> Option<PathBuf> {
    [
        "libghostty-vt-fat.a",
        "libghostty-vt.a",
        "ghostty-vt-static.lib",
    ]
    .iter()
    .map(|n| libdir.join(n))
    .find(|p| p.is_file())
}
