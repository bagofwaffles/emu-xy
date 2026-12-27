//! The OS board's three boot sources (`docs/board.md`, "Boot source"): the downloaded
//! waffle-boot (a board file with no `[images] flash` or `bootloader`), a bootloader file in its
//! place, and a unit's SPI flash image.
//!
//! - **Default:** waffle-boot is "downloaded" from a fake release on 127.0.0.1 serving a local
//!   build (no network) into a per-user folder of the test's own (`EMU_XY_CONFIG_DIR`); both
//!   cores boot it from the built flash, the ROM kernel loads the OS on each, and both OSes run
//!   their boot steps to where m2_os's flash-dump run gets on this content-less card (the
//!   master's `init_db`, the slave's `init_amp_start`). Before the download the board refuses
//!   to build, saying what to do.
//! - **Bootloader file / flash file:** the master's flash holds what the source says, and the
//!   master's ROM boots the slot from it (the first stage's `adi_rom_Boot`).
//!
//! Needs `$OPXY_IMAGES` (`blackfin/bin/os.ldr`; the flash case also `opxy_flash.bin`), the OS's
//! name table (`$OPXY_IMAGES/../tools/names/functions.tsv`) and, for the waffle-boot cases,
//! `$WAFFLE_BOOT_LDR`, a waffle-boot image (a local build's `build/bf703/waffle-boot.ldr` or a
//! release's); reports itself SKIPPED otherwise.

#[path = "support/fake_release.rs"]
mod fake_release;

use board::boot::BootSource;
use board::os::{run_file_until, End, MASTER, SLAVE};
use board::BoardFile;
use cli::run::build_core;
use std::path::{Path, PathBuf};

fn inputs() -> Option<(PathBuf, PathBuf)> {
    let images = PathBuf::from(std::env::var_os("OPXY_IMAGES")?);
    let tools = images.parent()?.join("tools");
    let ok =
        images.join("blackfin/bin/os.ldr").is_file() && tools.join("names/functions.tsv").is_file();
    ok.then_some((images, tools))
}

/// The local waffle-boot image `$WAFFLE_BOOT_LDR` names.
fn waffle_boot() -> Option<Vec<u8>> {
    std::fs::read(std::env::var_os("WAFFLE_BOOT_LDR")?).ok()
}

/// An OS board with no boot source named: no `[images]`, and no bootloader name table (the
/// factory bootloader's would name the wrong addresses).
fn board_file(images: &Path, tools: &Path) -> BoardFile {
    let text = format!(
        "[cpu]\ntier = \"translator\"\n[os]\nos = {:?}\nfunctions = {:?}\nstall_ms = 1000\n",
        images.join("blackfin/bin/os.ldr"),
        tools.join("names/functions.tsv"),
    );
    BoardFile::parse(&text, images).expect("board file")
}

#[test]
fn with_no_flash_named_waffle_boot_boots_both_oses() {
    let (Some((images, tools)), Some(wb)) = (inputs(), waffle_boot()) else {
        eprintln!(
            "SKIPPED: needs OPXY_IMAGES with blackfin/bin/os.ldr and ../tools, and WAFFLE_BOOT_LDR"
        );
        return;
    };
    // this test's own per-user folder: the only test here that reads it
    let config = std::env::temp_dir().join(format!("boot-source-config-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&config);
    std::env::set_var("EMU_XY_CONFIG_DIR", &config);
    let file = board_file(&images, &tools);
    assert_eq!(file.boot(), BootSource::WaffleBoot);
    assert!(!file.boot().available());
    let e = file.boot().flash(images::Model::OpXy).unwrap_err();
    assert!(e.contains("fetch-waffle-boot"), "{e}");
    let url = fake_release::serve(fake_release::Release {
        tag: "v0.0.1-test".into(),
        image: wb.clone(),
        sums: Some(fake_release::sums_for(&wb)),
    });
    let dir = board::boot::waffle_boot_dir().unwrap();
    let fetched = cli::fetch::fetch_latest(&url, &dir, &mut |_| {}).expect("fetch");
    assert!(fetched.updated);
    assert!(file.boot().available());
    assert_eq!(
        file.boot().describe(),
        "waffle-boot 0.0.1-test (downloaded)"
    );
    let t0 = std::time::Instant::now();
    let (end, board) = run_file_until(
        &file,
        build_core(file.cpu.tier),
        build_core(file.cpu.tier),
        6_000_000_000,
        |m| {
            m[0].steps.iter().any(|(_, s)| s == "init_db")
                && m[1].steps.iter().any(|(_, s)| s == "init_amp_start")
        },
    )
    .expect("board");
    eprintln!("{end:?} after {:?}\n{}", t0.elapsed(), board.report());
    // The flash built around the downloaded waffle-boot (which writes its start log as it runs,
    // so the first stage and the slot are compared, not every byte).
    let f = images::flash::FlashImage::parse(board.flash.contents()).unwrap();
    assert_eq!(f.selected_slot_bytes(), wb);
    assert_eq!(&f.data[..f.spiboot_len], &images::first_stage::ldr()[..]);
    assert_eq!(
        end,
        End::Reached,
        "the master reached init_db, the slave init_amp_start"
    );
    for core in [MASTER, SLAVE] {
        assert!(
            board.os_loaded(core),
            "core {core:?}: the ROM loaded the OS"
        );
        let m = board.marks(core);
        assert!(m.os_ns.is_some(), "core {core:?}: the OS's part began");
        let steps: Vec<&str> = m.steps.iter().map(|(_, n)| n.as_str()).collect();
        assert!(steps.contains(&"main_init"), "core {core:?}: {steps:?}");
    }
}

/// Run `file`'s board for 50 ms of guest time: long enough for the master's ROM to boot its
/// first stage and the slot that names.
fn first_50_ms(file: &BoardFile) -> board::os::OsBoard {
    let (end, board) = run_file_until(
        file,
        build_core(file.cpu.tier),
        build_core(file.cpu.tier),
        50_000_000,
        |_| false,
    )
    .expect("board");
    assert_eq!(end, End::Limit, "{}", board.report());
    board
}

/// The master's ROM booted a flash slot: the reset path's FINAL (the first stage), then
/// `adi_rom_Boot`'s hand-overs (the slot's INIT block, its FINAL).
fn booted_a_slot(board: &board::os::OsBoard) -> bool {
    board.handovers(MASTER) >= 3
}

#[test]
fn a_bootloader_file_is_booted_in_waffle_boots_place() {
    let (Some((images, tools)), Some(wb)) = (inputs(), waffle_boot()) else {
        eprintln!(
            "SKIPPED: needs OPXY_IMAGES with blackfin/bin/os.ldr and ../tools, and WAFFLE_BOOT_LDR"
        );
        return;
    };
    let dir = std::env::temp_dir().join(format!("boot-source-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let p = dir.join("bootloader.ldr");
    std::fs::write(&p, &wb).unwrap();
    let mut file = board_file(&images, &tools);
    file.set_boot(BootSource::from_option("--bootloader", p.to_str().unwrap()).unwrap());
    let board = first_50_ms(&file);
    let f = images::flash::FlashImage::parse(board.flash.contents()).unwrap();
    assert_eq!(
        f.selected_slot_bytes(),
        wb,
        "the file's stream is in the slot"
    );
    assert!(booted_a_slot(&board), "{}", board.report());
    std::fs::remove_dir_all(&dir).ok();
}

#[test]
fn a_flash_image_is_booted_as_it_is() {
    let Some((images, tools)) = inputs() else {
        eprintln!("SKIPPED: needs OPXY_IMAGES with blackfin/bin/os.ldr and ../tools");
        return;
    };
    let dump = images.join("opxy_flash.bin");
    if !dump.is_file() {
        eprintln!("SKIPPED: needs OPXY_IMAGES/opxy_flash.bin");
        return;
    }
    let mut file = board_file(&images, &tools);
    file.set_boot(BootSource::Flash(dump.clone()));
    let board = first_50_ms(&file);
    assert_eq!(board.flash.contents(), std::fs::read(&dump).unwrap());
    assert!(booted_a_slot(&board), "{}", board.report());
}
