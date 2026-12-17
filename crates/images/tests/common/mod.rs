//! Shared helpers: locating `$OPXY_IMAGES` and the maintainers' Python tools, scratch dirs.
#![allow(dead_code)]

use std::path::{Path, PathBuf};
use std::process::Command;

/// `$OPXY_IMAGES`, or `None` after printing why the test is skipped.
pub fn images(test: &str) -> Option<PathBuf> {
    match std::env::var_os("OPXY_IMAGES") {
        Some(p) if !p.is_empty() => Some(PathBuf::from(p)),
        _ => {
            println!("SKIPPED {test}: OPXY_IMAGES is unset");
            None
        }
    }
}

/// A file under `$OPXY_IMAGES`, or `None` (skipped) when it is missing.
pub fn image_file(test: &str, rel: &str) -> Option<PathBuf> {
    let p = images(test)?.join(rel);
    if p.exists() {
        Some(p)
    } else {
        println!("SKIPPED {test}: {} not found", p.display());
        None
    }
}

/// A Python reference tool: `$OPXY_REF_DIR/<rel>`, else `$OPXY_IMAGES/../<rel>`.
/// `None` (skipped) when it or `python3` is unavailable.
pub fn python_tool(test: &str, rel: &str) -> Option<PathBuf> {
    let root = match std::env::var_os("OPXY_REF_DIR") {
        Some(p) if !p.is_empty() => PathBuf::from(p),
        _ => images(test)?.join(".."),
    };
    let tool = root.join(rel);
    if !tool.exists() {
        println!("SKIPPED {test}: {} not found", tool.display());
        return None;
    }
    let ok = Command::new("python3")
        .args(["-I", "-c", "import struct, json"])
        .status()
        .map(|s| s.success())
        .unwrap_or(false);
    if !ok {
        println!("SKIPPED {test}: python3 is not available");
        return None;
    }
    Some(tool)
}

/// Runs `python3 -I tool args...`, panicking with its output on failure.
pub fn run_python(tool: &Path, args: &[&str]) {
    let out = Command::new("python3")
        .arg("-I")
        .arg(tool)
        .args(args)
        .output()
        .expect("run python3");
    assert!(
        out.status.success(),
        "{} failed:\n{}{}",
        tool.display(),
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    );
}

/// A fresh scratch directory for `test` under the target directory.
pub fn scratch(test: &str) -> PathBuf {
    let d = Path::new(env!("CARGO_TARGET_TMPDIR"))
        .join("wp04")
        .join(test);
    let _ = std::fs::remove_dir_all(&d);
    std::fs::create_dir_all(&d).unwrap();
    d
}

/// First differing byte, for assertion messages.
pub fn first_diff(a: &[u8], b: &[u8]) -> String {
    match a.iter().zip(b).position(|(x, y)| x != y) {
        Some(i) => format!("first difference at {i:#x}: {:#04x} vs {:#04x}", a[i], b[i]),
        None => format!("sizes {:#x} vs {:#x}", a.len(), b.len()),
    }
}

/// Recursively copies a directory.
pub fn copy_dir(from: &Path, to: &Path) {
    std::fs::create_dir_all(to).unwrap();
    for e in std::fs::read_dir(from).unwrap() {
        let e = e.unwrap();
        let t = to.join(e.file_name());
        if e.file_type().unwrap().is_dir() {
            copy_dir(&e.path(), &t);
        } else {
            std::fs::copy(e.path(), t).unwrap();
        }
    }
}
