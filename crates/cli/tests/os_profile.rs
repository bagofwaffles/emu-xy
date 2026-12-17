//! `[io] profile` (`board::os_profile`) samples the guest and never changes it.
//!
//! The same board file runs headless twice (`board::os_io::run_file`, what `emu-xy run --out`
//! does) from reset to `OS_PROFILE_MS` of guest time (default 200), once as it is and once with
//! `[io] profile = true` sampling every 10 us from 20 ms on. The report and every other file the
//! run writes must be byte-identical; `profile.txt` must exist with one `(total)` line per core
//! counting every point of the window. Needs `$OPXY_IMAGES` as `os_observers.rs` does and
//! reports itself SKIPPED otherwise; run in release.

use board::BoardFile;
use cli::run::build_core;
use std::path::{Path, PathBuf};

fn inputs() -> Option<(PathBuf, PathBuf)> {
    let images = PathBuf::from(std::env::var_os("OPXY_IMAGES")?);
    let tools = images.parent()?.join("tools");
    let ok = images.join("opxy_flash.bin").is_file()
        && images.join("blackfin/bin/os.ldr").is_file()
        && tools.join("bootloader/functions.tsv").is_file()
        && tools.join("names/functions.tsv").is_file();
    ok.then_some((images, tools))
}

fn board(images: &Path, tools: &Path, limit_ns: u64, io: &str) -> BoardFile {
    let text = format!(
        "[images]\nflash = {:?}\n[names]\nfunctions = {:?}\n[cpu]\ntier = \"translator\"\n\
         [run]\nlimit_ns = {limit_ns}\n[os]\nos = {:?}\nfunctions = {:?}\nstall_ms = 100000\n{io}",
        images.join("opxy_flash.bin"),
        tools.join("bootloader/functions.tsv"),
        images.join("blackfin/bin/os.ldr"),
        tools.join("names/functions.tsv"),
    );
    BoardFile::parse(&text, images).expect("board file")
}

fn files(dir: &Path) -> Vec<(String, Vec<u8>)> {
    let mut v: Vec<(String, Vec<u8>)> = std::fs::read_dir(dir)
        .expect("out dir")
        .map(|e| {
            let e = e.expect("entry");
            let name = e.file_name().to_string_lossy().into_owned();
            (name, std::fs::read(e.path()).expect("read"))
        })
        .filter(|(n, _)| n != "profile.txt")
        .collect();
    v.sort();
    v
}

#[test]
fn the_profile_changes_nothing_and_counts_every_point() {
    let Some((images, tools)) = inputs() else {
        eprintln!("SKIPPED: OPXY_IMAGES with the images and name tables not set");
        return;
    };
    let ms: u64 = std::env::var("OS_PROFILE_MS")
        .ok()
        .and_then(|v| v.parse().ok())
        .unwrap_or(200);
    let limit = ms * 1_000_000;
    let tmp = std::env::temp_dir().join(format!("emu-xy-os-profile-{}", std::process::id()));
    let (a, b) = (tmp.join("plain"), tmp.join("profiled"));
    let fa = board(&images, &tools, limit, "");
    let fb = board(
        &images,
        &tools,
        limit,
        "[io]\nprofile = true\nprofile_from_ms = 20\nprofile_every_us = 10\n",
    );
    for (f, out) in [(&fa, &a), (&fb, &b)] {
        board::os_io::run_file(f, build_core(f.cpu.tier), build_core(f.cpu.tier), &[], out)
            .expect("run");
    }
    assert_eq!(
        files(&a),
        files(&b),
        "the profile changed what the run wrote"
    );
    let text = std::fs::read_to_string(b.join("profile.txt")).expect("profile.txt");
    // the points from 20 ms to the limit, both included (no profile_to_ms: to the run's end)
    let points = (limit - 20_000_000) / 10_000 + 1;
    for core in ["master", "slave"] {
        let total = text
            .lines()
            .find(|l| l.starts_with(&format!("{core}\t(total)\t")))
            .unwrap_or_else(|| panic!("no {core} total in:\n{text}"));
        let n: u64 = total.split('\t').nth(2).unwrap().parse().unwrap();
        // the run's last quantum may end past the limit and take the last point or not
        assert!(
            n == points || n + 1 == points,
            "{core}: {n} samples, {points} points"
        );
    }
    let _ = std::fs::remove_dir_all(&tmp);
}
