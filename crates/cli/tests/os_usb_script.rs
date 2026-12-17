//! USB from the input script (`docs/devices/input_script.md` "USB"):
//! on waffle-boot's bench, its held mode's mass storage takes a file's blocks at an LBA and
//! gives them back identically, its CDC ACM port answers a frame, and the cable comes out and
//! goes in again with a fresh enumeration; `usb.log`, `cdc.log`, the read files and the end of
//! `os_report.txt` are the same on both `cpu-bf` tiers.
//!
//! Needs the bench: `WB_USB_BENCH` names a board file of waffle-boot's (an `[os]` board whose
//! flash holds waffle-boot) with `[usb] host = true`; the run's limit is set here. The device
//! offers its disk after menu item 1 (key 6) in held mode, which the bench reaches by itself.
//! Reports itself SKIPPED without it. `#[ignore]`: run in release with `--ignored`; the
//! interpreter's run is a few minutes.
//!
//! The CDC bytes are one frame of waffle-boot's own link protocol (message 01, which its held
//! mode answers with 02 and the same payload); any bytes that draw an answer would do.

use board::os_io::{run_file_with, SendAll};
use board::{BoardFile, Tier};
use cli::run::build_core;
use std::path::{Path, PathBuf};

/// Message 01 with the payload "waff" (route 0x21, sequence 0), framed.
const PING: &str = "0221080104776166669c00";

fn bench() -> Option<BoardFile> {
    let p = PathBuf::from(std::env::var_os("WB_USB_BENCH")?);
    let mut f = BoardFile::load(&p).ok()?;
    f.usb.as_ref().filter(|u| u.host)?;
    f.run.limit_ns = Some(9_400_000_000);
    Some(f)
}

fn script(dir: &Path) -> Vec<devices::script::Event> {
    std::fs::create_dir_all(dir).expect("dir");
    let blocks: Vec<u8> = (0..16 * 512).map(|i| (i * 7 + 3) as u8).collect();
    std::fs::write(dir.join("blocks.bin"), &blocks).expect("blocks");
    let text = format!(
        "8000ms key 6 down\n8100ms key 6 up\n8600ms usb cdc send {PING}\n\
         8700ms usb msc write 2048 blocks.bin\n8700ms usb msc read 2048 16 back.bin\n\
         8800ms usb unplug\n8900ms usb plug\n9300ms usb msc read 2048 16 replug.bin\n"
    );
    std::fs::write(dir.join("usb.txt"), text).expect("script");
    cli::run::read_script(&dir.join("usb.txt")).expect("script parses")
}

/// The files a run's USB events leave, and the end digest of its report.
fn run(file: &BoardFile, tier: Tier, events: &[devices::script::Event], out: &Path) -> Vec<String> {
    let _ = std::fs::remove_dir_all(out);
    let t0 = std::time::Instant::now();
    run_file_with(
        file,
        build_core(tier),
        build_core(tier),
        events,
        Some(out),
        &mut SendAll,
    )
    .expect("run");
    eprintln!("{tier:?}: {:?}", t0.elapsed());
    let read = |n: &str| std::fs::read_to_string(out.join(n)).unwrap_or_default();
    let report = read("os_report.txt");
    let end: Vec<&str> = report
        .lines()
        .skip_while(|l| !l.starts_with("now_ns"))
        .collect();
    vec![
        read("usb.log"),
        read("cdc.log"),
        read("inputs.txt"),
        end.join("\n"),
        format!("{:?}", std::fs::read(out.join("back.bin")).ok()),
        format!("{:?}", std::fs::read(out.join("replug.bin")).ok()),
    ]
}

#[test]
#[ignore]
fn blocks_round_trip_cdc_answers_and_replug_on_both_tiers() {
    let Some(file) = bench() else {
        eprintln!("SKIPPED: WB_USB_BENCH (a waffle-boot board file with [usb] host) not set");
        return;
    };
    let tmp = PathBuf::from(env!("CARGO_TARGET_TMPDIR")).join("os_usb_script");
    let events = script(&tmp);
    let t = run(&file, Tier::Translator, &events, &tmp.join("translator"));
    let usb = &t[0];
    eprintln!("{usb}{}", t[1]);
    let blocks = std::fs::read(tmp.join("blocks.bin")).expect("blocks");
    let back = std::fs::read(tmp.join("translator/back.bin")).expect("back.bin");
    assert_eq!(back, blocks, "the blocks read back are the blocks written");
    let again = std::fs::read(tmp.join("translator/replug.bin")).expect("replug.bin");
    assert_eq!(again, blocks, "and again after the re-plug");
    for want in [
        "msc ready: interface",
        "msc write10 lba 2048 blocks 16: passed, csw status 0, residue 0",
        "msc read lba 2048 blocks 16 to back.bin: done",
        "usb unplug",
        "host: detached",
        "msc read lba 2048 blocks 16 to replug.bin: done",
    ] {
        assert!(usb.contains(want), "{want}");
    }
    assert_eq!(
        usb.matches("host: configured").count(),
        3,
        "main set, disk set, re-plug"
    );
    let cdc: Vec<&str> = t[1].lines().collect();
    assert!(cdc[0].ends_with(&format!(" tx cdc {PING}")), "{cdc:?}");
    assert!(
        cdc.iter().any(|l| l.contains(" rx cdc ")),
        "an answer: {cdc:?}"
    );
    let i = run(&file, Tier::Interp, &events, &tmp.join("interp"));
    for (k, (a, b)) in t.iter().zip(&i).enumerate() {
        assert!(a == b, "output {k} differs between the tiers");
    }
}
