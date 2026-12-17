//! The translator's code version for the persistent code cache (`docs/translator.md`, "The
//! persistent code cache"): a hash of everything the generated code depends on at build time,
//! exported as `CPU_BF_CODE_VERSION`. A cached block is used only by a build with the same
//! version, so any change to this crate, to `cpu-api` (the `Regs` layout), to the locked
//! dependency versions (Cranelift), to the enabled features or to the compiler starts a new
//! cache.

use std::hash::{Hash, Hasher};
use std::path::{Path, PathBuf};

fn files(dir: &Path, out: &mut Vec<PathBuf>) {
    let Ok(rd) = std::fs::read_dir(dir) else {
        return;
    };
    for e in rd.flatten() {
        let p = e.path();
        if p.is_dir() {
            files(&p, out);
        } else {
            out.push(p);
        }
    }
}

fn main() {
    let here = PathBuf::from(std::env::var("CARGO_MANIFEST_DIR").expect("manifest dir"));
    // The workspace root as a plain prefix of `here` (no `..`), so that `strip_prefix` below
    // hashes paths relative to it: the version is then the same wherever the checkout is.
    let root = here
        .parent()
        .and_then(Path::parent)
        .unwrap_or(&here)
        .to_path_buf();
    let mut list = Vec::new();
    files(&here.join("src"), &mut list);
    files(&root.join("crates/cpu-api/src"), &mut list);
    list.push(here.join("Cargo.toml"));
    list.push(root.join("Cargo.lock"));
    list.sort();
    // `DefaultHasher::new()` has fixed keys: the same inputs give the same version.
    let mut h = std::collections::hash_map::DefaultHasher::new();
    for p in &list {
        p.strip_prefix(&root).unwrap_or(p).hash(&mut h);
        std::fs::read(p).unwrap_or_default().hash(&mut h);
    }
    let rustc = std::env::var("RUSTC").unwrap_or_else(|_| "rustc".into());
    let v = std::process::Command::new(rustc)
        .arg("-V")
        .output()
        .map(|o| o.stdout)
        .unwrap_or_default();
    v.hash(&mut h);
    std::env::var("TARGET").unwrap_or_default().hash(&mut h);
    let mut feats: Vec<String> = std::env::vars()
        .map(|(k, _)| k)
        .filter(|k| k.starts_with("CARGO_FEATURE_"))
        .collect();
    feats.sort();
    feats.hash(&mut h);
    println!("cargo:rustc-env=CPU_BF_CODE_VERSION={:016x}", h.finish());
    println!("cargo:rerun-if-changed=src");
    println!("cargo:rerun-if-changed=Cargo.toml");
    println!("cargo:rerun-if-changed=../cpu-api/src");
    println!("cargo:rerun-if-changed=../../Cargo.lock");
}
