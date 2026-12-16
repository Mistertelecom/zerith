//! Ensures `clang_rt.osx` is linked on macOS when `fastembed`/`ort-sys` pulls in
//! CoreML availability checks (`___isPlatformVersionAtLeast`) under thin LTO.

use std::path::{Path, PathBuf};
use std::process::Command;

fn main() {
    println!("cargo:rerun-if-changed=build.rs");
    println!("cargo:rerun-if-env-changed=CC");

    if std::env::var("CARGO_CFG_TARGET_OS").as_deref() != Ok("macos") {
        return;
    }
    if std::env::var_os("CARGO_FEATURE_SEMANTIC_FASTEMBED").is_none() {
        return;
    }

    let cc = std::env::var("CC").unwrap_or_else(|_| "clang".to_string());
    if let Some(darwin_dir) = find_darwin_rt_dir(&cc) {
        println!("cargo:rustc-link-search=native={}", darwin_dir.display());
        println!("cargo:rustc-link-lib=static=clang_rt.osx");
    }
}

fn find_darwin_rt_dir(cc: &str) -> Option<PathBuf> {
    if let Ok(out) = Command::new(cc).arg("--print-resource-dir").output() {
        if out.status.success() {
            let dir = String::from_utf8_lossy(&out.stdout).trim().to_string();
            if !dir.is_empty() {
                let candidate = Path::new(&dir).join("lib").join("darwin");
                if candidate.join("libclang_rt.osx.a").is_file() {
                    return Some(candidate);
                }
            }
        }
    }

    let out = Command::new(cc).arg("--print-search-dirs").output().ok()?;
    if !out.status.success() {
        return None;
    }
    let stdout = String::from_utf8_lossy(&out.stdout);
    let libs_line = stdout
        .lines()
        .find_map(|l| l.strip_prefix("libraries: ="))?;
    for entry in libs_line
        .split(':')
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        let candidate = Path::new(entry).join("lib").join("darwin");
        if candidate.join("libclang_rt.osx.a").is_file() {
            return Some(candidate);
        }
    }
    None
}
