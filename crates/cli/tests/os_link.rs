//! `link.log` (`docs/cli.md` "Outputs", `devices::link`): an `[os]`
//! run with an output writes the master's UART0/1 bytes, identically on both `cpu-bf` tiers,
//! and a plain run keeps no capture.
//!
//! (a) From reset on the content-less board to `OS_LINK_RESET_MS` (default 300): the factory
//! bootloader's and OS's exchanges with both peers. (b) From the content board's 3.6 s snapshot
//! `OS_OBS_SNAP` (as `os_observers.rs`) with [`PLAY`] to
//! `OS_LINK_PLAY_MS` (default 4000): the input script's injection reaches the master as an `rx`
//! line, and the master's answers follow. Both need `$OPXY_IMAGES` as `m2_os.rs` does and report
//! themselves SKIPPED otherwise; run in release.

use board::os::{board_from_file, Observers};
use board::os_io::{run_file_with, SendAll};
use board::{BoardFile, Tier};
use cli::run::build_core;
use std::path::{Path, PathBuf};

/// PLAY (key 0x33) pressed at 3.9 s, for 50 ms.
const PLAY: &str = "3900ms key 0x33 down\n3950ms key 0x33 up\n";

fn inputs() -> Option<(PathBuf, PathBuf)> {
    let images = PathBuf::from(std::env::var_os("OPXY_IMAGES")?);
    let tools = images.parent()?.join("tools");
    let ok = images.join("opxy_flash.bin").is_file()
        && images.join("blackfin/bin/os.ldr").is_file()
        && tools.join("bootloader/functions.tsv").is_file()
        && tools.join("names/functions.tsv").is_file();
    ok.then_some((images, tools))
}

fn limit(var: &str, default_ms: u64) -> u64 {
    std::env::var(var)
        .ok()
        .and_then(|v| v.parse().ok())
        .unwrap_or(default_ms)
        * 1_000_000
}

/// `file` run to its limit on `tier` with `events`, writing to a fresh `dir`; returns
/// `link.log`.
fn link_log(file: &BoardFile, tier: Tier, events: &[devices::script::Event], dir: &Path) -> String {
    let _ = std::fs::remove_dir_all(dir);
    run_file_with(
        file,
        build_core(tier),
        build_core(tier),
        events,
        Some(dir),
        &mut SendAll,
    )
    .expect("run");
    std::fs::read_to_string(dir.join("link.log")).expect("link.log written")
}

/// Both tiers' `link.log`, which must be equal; checks each line's shape and that `ns` never
/// falls.
fn both_tiers(file: &BoardFile, events: &[devices::script::Event], name: &str) -> String {
    let tmp = PathBuf::from(env!("CARGO_TARGET_TMPDIR")).join(name);
    let i = link_log(file, Tier::Interp, events, &tmp.join("interp"));
    let t = link_log(file, Tier::Translator, events, &tmp.join("translator"));
    assert!(i == t, "link.log differs between the tiers ({name})");
    let mut last = 0u64;
    for l in i.lines() {
        let f: Vec<&str> = l.split(' ').collect();
        assert_eq!(f.len(), 4, "{l}");
        let ns: u64 = f[0].parse().expect("ns");
        assert!(ns >= last, "ns falls at {l}");
        last = ns;
        assert!(matches!(f[1], "tx" | "rx"), "{l}");
        assert!(matches!(f[2], "uart0" | "uart1"), "{l}");
        assert!(
            !f[3].is_empty()
                && f[3].len().is_multiple_of(2)
                && f[3].bytes().all(|c| matches!(c, b'0'..=b'9' | b'a'..=b'f')),
            "{l}"
        );
    }
    eprintln!("{name}: {} lines, equal on both tiers", i.lines().count());
    i
}

fn has(log: &str, dir: &str, port: &str) -> bool {
    log.lines()
        .any(|l| l.split(' ').nth(1) == Some(dir) && l.split(' ').nth(2) == Some(port))
}

/// (a) From reset.
#[test]
#[ignore = "hundreds of ms of guest time from reset on both tiers; needs OPXY_IMAGES; release"]
fn link_log_is_the_same_on_both_tiers_from_reset() {
    let Some((images, tools)) = inputs() else {
        eprintln!("SKIPPED: needs OPXY_IMAGES");
        return;
    };
    let text = format!(
        "[images]\nflash = {:?}\n[names]\nfunctions = {:?}\n[run]\nlimit_ns = {}\n\
         [os]\nos = {:?}\nfunctions = {:?}\n",
        images.join("opxy_flash.bin"),
        tools.join("bootloader/functions.tsv"),
        limit("OS_LINK_RESET_MS", 300),
        images.join("blackfin/bin/os.ldr"),
        tools.join("names/functions.tsv"),
    );
    let file = BoardFile::parse(&text, &images).expect("board file");
    let log = both_tiers(&file, &[], "os_link_reset");
    for (dir, port) in [("tx", "uart0"), ("rx", "uart0")] {
        assert!(has(&log, dir, port), "no {dir} {port} line:\n{log}");
    }
    // a plain board (no output asked for) keeps no capture
    let plain = board_from_file(
        &file,
        build_core(Tier::Translator),
        build_core(Tier::Translator),
        Observers::NONE,
    )
    .expect("board");
    assert!(plain.link_log().is_none());
}

/// `[os] crc = "s06"` on the factory boot from reset, the same schedule with and without
/// it: `link.log` and `screen.txt` equal, and every frame towards the core carries the computed
/// check byte. The peers' state hash differing is the witness that the key reached them: a lookup
/// peer's snapshot holds the table it found and a computing peer's holds none. On the translator,
/// where the first exchanges are inside the default limit. Says pass or fail and prints no frame.
#[test]
#[ignore = "hundreds of ms of guest time from reset, twice; needs OPXY_IMAGES; release"]
fn computing_the_check_byte_leaves_the_factory_link_unchanged() {
    let Some((images, tools)) = inputs() else {
        eprintln!("SKIPPED: needs OPXY_IMAGES");
        return;
    };
    let run = |key: &str, name: &str| {
        let text = format!(
            "[images]\nflash = {:?}\n[names]\nfunctions = {:?}\n[cpu]\ntier = \"translator\"\n\
             [run]\nlimit_ns = {}\n[os]\nos = {:?}\nfunctions = {:?}\n{key}\n",
            images.join("opxy_flash.bin"),
            tools.join("bootloader/functions.tsv"),
            limit("OS_LINK_RESET_MS", 300),
            images.join("blackfin/bin/os.ldr"),
            tools.join("names/functions.tsv"),
        );
        // the binary, for the state-hash lines its report ends with
        let dir = PathBuf::from(env!("CARGO_TARGET_TMPDIR")).join(name);
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).expect("dir");
        let board = dir.join("board.toml");
        std::fs::write(&board, text).expect("board file");
        let st = std::process::Command::new(env!("CARGO_BIN_EXE_emu-xy"))
            .arg("run")
            .arg(&board)
            .arg("--out")
            .arg(&dir)
            .stdout(std::process::Stdio::null())
            .status()
            .expect("emu-xy");
        assert!(st.success(), "fail: emu-xy {st}");
        let read = |f: &str| std::fs::read_to_string(dir.join(f)).expect(f);
        let bus = read("os_report.txt")
            .lines()
            .find(|l| l.starts_with("bus "))
            .expect("a bus state-hash line")
            .to_string();
        (read("link.log"), read("screen.txt"), bus)
    };
    let (log, screen, bus) = run("", "os_link_crc_lookup");
    let (log_s06, screen_s06, bus_s06) = run("crc = \"s06\"", "os_link_crc_s06");
    assert!(log == log_s06, "fail: link.log differs");
    assert!(screen == screen_s06, "fail: screen.txt differs");
    assert!(bus != bus_s06, "fail: the key did not reach the peers");
    let mut frames = 0;
    for l in log_s06
        .lines()
        .filter(|l| l.split(' ').nth(1) == Some("rx"))
    {
        let hex = l.split(' ').nth(3).expect("hex");
        let bytes: Vec<u8> = (0..hex.len() / 2)
            .map(|i| u8::from_str_radix(&hex[2 * i..2 * i + 2], 16).expect("hex"))
            .collect();
        for wire in bytes.split(|&b| b == 0).filter(|w| !w.is_empty()) {
            let raw = devices::uart::UartPeer::cobs_decode(wire);
            let (body, check) = raw.split_at(raw.len() - 1);
            assert!(
                devices::teserial::s06_crc(body) == check[0],
                "fail: a reply's check byte"
            );
            frames += 1;
        }
    }
    assert!(frames > 0, "fail: no reply in the window");
    eprintln!("pass: {frames} replies");
}

/// (b) The playing workload from the content snapshot.
#[test]
#[ignore = "hundreds of ms of guest time from a content snapshot on both tiers; needs OS_OBS_SNAP; release"]
fn link_log_is_the_same_on_both_tiers_while_playing() {
    let (Some((images, tools)), Some(snap)) = (inputs(), std::env::var_os("OS_OBS_SNAP")) else {
        eprintln!("SKIPPED: needs OPXY_IMAGES (with blackfin/content) and OS_OBS_SNAP");
        return;
    };
    let text = format!(
        "[images]\nflash = {:?}\n[names]\nfunctions = {:?}\n[run]\nlimit_ns = {}\n\
         [os]\nos = {:?}\ncontent = {:?}\nfunctions = {:?}\nstall_ms = 100000\n\
         fine_quantum_ns = 50\nrestore = {:?}\n",
        images.join("opxy_flash.bin"),
        tools.join("bootloader/functions.tsv"),
        limit("OS_LINK_PLAY_MS", 4000),
        images.join("blackfin/bin/os.ldr"),
        images.join("blackfin/content"),
        tools.join("names/functions.tsv"),
        PathBuf::from(snap),
    );
    let file = BoardFile::parse(&text, &images).expect("board file");
    let events = devices::script::parse(PLAY).expect("the script");
    let log = both_tiers(&file, &events, "os_link_play");
    // the script's PLAY press at 3.9 s reaches the master from the PSoC, which answers
    let first_rx = log
        .lines()
        .find(|l| l.contains(" rx uart0 "))
        .expect("an rx uart0 line");
    let ns: u64 = first_rx.split(' ').next().unwrap().parse().unwrap();
    assert!((3_900_000_000..3_901_000_000).contains(&ns), "{first_rx}");
    assert!(log
        .lines()
        .any(|l| l.contains(" tx uart0 ")
            && l.split(' ').next().unwrap().parse::<u64>().unwrap() > ns));
}

/// The binary with a report, on a board file that names neither a tier nor a stall window, runs past
/// the bootloader's half second in one function to the OS's own exchanges.
#[test]
#[ignore = "0.8 s of guest time from reset; needs OPXY_IMAGES; release"]
fn a_board_file_with_no_tier_boots_past_the_slaves_load() {
    let Some((images, tools)) = inputs() else {
        eprintln!("SKIPPED: needs OPXY_IMAGES");
        return;
    };
    let dir = PathBuf::from(env!("CARGO_TARGET_TMPDIR")).join("os_link_no_tier");
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).expect("dir");
    let board = dir.join("board.toml");
    let text = format!(
        "[images]\nflash = {:?}\n[names]\nfunctions = {:?}\n[run]\nlimit_ns = 800000000\n\
         [os]\nos = {:?}\nfunctions = {:?}\n",
        images.join("opxy_flash.bin"),
        tools.join("bootloader/functions.tsv"),
        images.join("blackfin/bin/os.ldr"),
        tools.join("names/functions.tsv"),
    );
    std::fs::write(&board, text).expect("board file");
    let st = std::process::Command::new(env!("CARGO_BIN_EXE_emu-xy"))
        .arg("run")
        .arg(&board)
        .arg("--out")
        .arg(&dir)
        .stdout(std::process::Stdio::null())
        .status()
        .expect("emu-xy");
    assert!(st.success(), "emu-xy {st}");
    let report = std::fs::read_to_string(dir.join("os_report.txt")).expect("report");
    assert_eq!(report.lines().next(), Some("end Limit"));
    let log = std::fs::read_to_string(dir.join("link.log")).expect("link.log");
    assert!(has(&log, "tx", "uart0") && has(&log, "rx", "uart0"));
}
