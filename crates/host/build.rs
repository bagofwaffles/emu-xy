//! The version the front ends show (`CONTRIBUTING.md`, "Versions"), exported as
//! `EMU_XY_VERSION` and `EMU_XY_COMMIT`.
//!
//! The workspace's `Cargo.toml` holds MAJOR.MINOR.PATCH; the patch number shown is PATCH plus the
//! number of commits since the base of that line: the tag `vMAJOR.MINOR.PATCH` when the checkout
//! has it, otherwise the last commit that changed the workspace's `version = ` line. Without git,
//! a git checkout or a full history (a source archive, a shallow clone), the version is the one
//! in `Cargo.toml`; the commit is HEAD's short hash, empty without a checkout.
//! `EMU_XY_VERSION_COUNTED` is `1` when the patch number was counted, else `0`.

use std::path::{Path, PathBuf};
use std::process::Command;

fn git(root: &Path, args: &[&str]) -> Option<String> {
    let o = Command::new("git")
        .arg("-C")
        .arg(root)
        .args(args)
        .output()
        .ok()?;
    if !o.status.success() {
        return None;
    }
    let s = String::from_utf8(o.stdout).ok()?;
    let s = s.trim();
    (!s.is_empty()).then(|| s.to_string())
}

/// The commit the version line starts from: the tag `v{version}`, else the last commit that
/// changed the workspace's `version = ` line.
fn base(root: &Path, version: &str) -> Option<String> {
    let tag = format!("refs/tags/v{version}^{{commit}}");
    if let Some(c) = git(root, &["rev-parse", "--verify", "--quiet", &tag]) {
        return Some(c);
    }
    git(
        root,
        &[
            "log",
            "-1",
            "--format=%H",
            "-G",
            "^version = \"",
            "HEAD",
            "--",
            "Cargo.toml",
        ],
    )
}

/// Whether `root` is the top of a git checkout (a source archive unpacked inside some other
/// checkout is not).
fn own_checkout(root: &Path) -> bool {
    let top = git(root, &["rev-parse", "--show-toplevel"]).map(PathBuf::from);
    match (top.and_then(|t| t.canonicalize().ok()), root.canonicalize()) {
        (Some(t), Ok(r)) => t == r,
        _ => false,
    }
}

/// Commits since the base; `None` in a shallow clone, where the history is cut.
fn count(root: &Path, version: &str) -> Option<u64> {
    if git(root, &["rev-parse", "--is-shallow-repository"])? != "false" {
        return None;
    }
    let base = base(root, version)?;
    git(root, &["rev-list", "--count", &format!("{base}..HEAD")])?
        .parse()
        .ok()
}

/// Rerun when HEAD moves: the worktree's `HEAD`, the branch's loose ref (or, while there is none,
/// the folder it would appear in) and `packed-refs`. Only paths that exist: Cargo reruns every
/// build for a missing one.
fn watch(root: &Path) {
    let path = |args: &[&str]| git(root, args).map(|p| root.join(p));
    let (Some(dir), Some(common)) = (
        path(&["rev-parse", "--git-dir"]),
        path(&["rev-parse", "--git-common-dir"]),
    ) else {
        return;
    };
    let mut watched: Vec<PathBuf> = vec![dir.join("HEAD"), common.join("packed-refs")];
    if let Some(r) = git(root, &["symbolic-ref", "-q", "HEAD"]) {
        let loose = common.join(&r);
        match loose.parent() {
            Some(p) if !loose.exists() => watched.push(p.to_path_buf()),
            _ => watched.push(loose),
        }
    }
    watched.push(common.join("refs/tags"));
    for p in watched.iter().filter(|p| p.exists()) {
        println!("cargo:rerun-if-changed={}", p.display());
    }
}

fn main() {
    println!("cargo:rerun-if-changed=build.rs");
    let here = PathBuf::from(std::env::var("CARGO_MANIFEST_DIR").expect("manifest dir"));
    let root = here.join("../..");
    let version = std::env::var("CARGO_PKG_VERSION").expect("package version");
    let own = own_checkout(&root);
    if own {
        watch(&root);
    }
    let commit = own
        .then(|| git(&root, &["rev-parse", "--short=10", "HEAD"]))
        .flatten()
        .unwrap_or_default();
    let counted = own.then(|| count(&root, &version)).flatten();
    println!(
        "cargo:rustc-env=EMU_XY_VERSION_COUNTED={}",
        u8::from(counted.is_some())
    );
    let shown = match counted {
        Some(n) => {
            let mut p = version.splitn(3, '.');
            let (major, minor) = (p.next().unwrap_or("0"), p.next().unwrap_or("0"));
            let patch: u64 = p
                .next()
                .and_then(|s| s.split(['-', '+']).next())
                .and_then(|s| s.parse().ok())
                .unwrap_or(0);
            format!("{major}.{minor}.{}", patch + n)
        }
        None => version,
    };
    println!("cargo:rustc-env=EMU_XY_VERSION={shown}");
    println!("cargo:rustc-env=EMU_XY_COMMIT={commit}");
}
