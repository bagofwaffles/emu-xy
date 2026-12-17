//! The images an `[os]` run leaves behind in its output directory
//! (`board::os_images`, `docs/cli.md` "Outputs"): `flash.bin` and, with `[os] emmc`,
//! `card.emmc`, each as it stands after the run, and each accepted as the next run's input.
//!
//! (a) Identity: a short boot from reset writes both files byte-identical to its inputs, and a
//! second run from those files ends in the same report.
//! (b) Changes: page programs and a sector erase sent through the master's SPI2 registers (the
//! polled sequence the bootloader's flash driver uses, `devices::spi2`'s tests) and sectors
//! written and erased in the card store (which the RSI writes through, `devices::rsi`'s tests)
//! appear in the files; a board built from the files reads them back, through SPI2 and the
//! store.
//!
//! Needs `$OPXY_IMAGES` as `m2_os.rs` does; reports itself SKIPPED otherwise.

use board::os::{board_from_file, build_emmc, Observers, OsBoard, MASTER};
use board::os_images::{CARD_FILE, FLASH_FILE};
use board::BoardFile;
use cli::run::{build_core, execute, RunArgs};
use cpu_api::{Bus, Width};
use devices::spi2::{CLK, CTL, RFIFO, RWC, RXCTL, SLVSEL, STAT, STAT_TF, TFIFO, TWC, TXCTL};
use images::emmc::{EmmcImage, Partition, SECTOR};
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

/// A fresh directory for one test.
fn scratch(name: &str) -> PathBuf {
    let d = std::env::temp_dir().join(format!("os_images_{name}_{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&d);
    std::fs::create_dir_all(&d).unwrap();
    d
}

/// A board file over `flash` and the card container `emmc`, run to `limit_ms`.
fn board_text(flash: &Path, emmc: &Path, tools: &Path, limit_ms: u64) -> String {
    format!(
        "[images]\nflash = {:?}\n[names]\nfunctions = {:?}\n[cpu]\ntier = \"translator\"\n\
         [run]\nlimit_ns = {}\n[os]\nemmc = {:?}\nfunctions = {:?}\n",
        flash,
        tools.join("bootloader/functions.tsv"),
        limit_ms * 1_000_000,
        emmc,
        tools.join("names/functions.tsv"),
    )
}

/// The card `[os] os` builds (no content), written as a container.
fn card_file(images: &Path, dir: &Path) -> PathBuf {
    let p = dir.join("in.emmc");
    build_emmc(&images.join("blackfin/bin/os.ldr"), None)
        .unwrap()
        .write_to(&p)
        .unwrap();
    p
}

/// `emu-xy run BOARD --out OUT`.
fn run(board: &Path, out: &Path) -> String {
    let args = RunArgs {
        board: board.to_path_buf(),
        out: Some(out.to_path_buf()),
        ..RunArgs::default()
    };
    let o = execute(&args).expect("run");
    cli::run::summary(&o)
}

#[test]
fn identity_round_trip_and_files_accepted_as_input() {
    let Some((images, tools)) = inputs() else {
        eprintln!(
            "SKIPPED: set OPXY_IMAGES to a directory with opxy_flash.bin and blackfin/bin/os.ldr"
        );
        return;
    };
    let dir = scratch("identity");
    let flash_in = images.join("opxy_flash.bin");
    let card_in = card_file(&images, &dir);
    let a = dir.join("a");
    let board_a = dir.join("a.toml");
    std::fs::write(&board_a, board_text(&flash_in, &card_in, &tools, 60)).unwrap();
    run(&board_a, &a);
    let flash_a = std::fs::read(a.join(FLASH_FILE)).unwrap();
    assert!(
        flash_a == std::fs::read(&flash_in).unwrap(),
        "a run that programs nothing writes its input flash"
    );
    let card_a = std::fs::read(a.join(CARD_FILE)).unwrap();
    assert!(
        card_a == std::fs::read(&card_in).unwrap(),
        "a run that writes no sector writes its input card"
    );
    // The files as the next run's inputs: the same run.
    let b = dir.join("b");
    let board_b = dir.join("b.toml");
    std::fs::write(
        &board_b,
        board_text(&a.join(FLASH_FILE), &a.join(CARD_FILE), &tools, 60),
    )
    .unwrap();
    run(&board_b, &b);
    for f in ["os_report.txt", FLASH_FILE, CARD_FILE] {
        assert!(
            std::fs::read(a.join(f)).unwrap() == std::fs::read(b.join(f)).unwrap(),
            "{f} differs between the run and the run from its files"
        );
    }
    // A board without `[os] emmc` builds its card and writes only the flash.
    let c = dir.join("c");
    let board_c = dir.join("c.toml");
    std::fs::write(
        &board_c,
        format!(
            "[images]\nflash = {:?}\n[names]\nfunctions = {:?}\n[cpu]\ntier = \"translator\"\n\
             [run]\nlimit_ns = 1000000\n[os]\nos = {:?}\nfunctions = {:?}\n",
            flash_in,
            tools.join("bootloader/functions.tsv"),
            images.join("blackfin/bin/os.ldr"),
            tools.join("names/functions.tsv"),
        ),
    )
    .unwrap();
    run(&board_c, &c);
    assert!(c.join(FLASH_FILE).is_file());
    assert!(!c.join(CARD_FILE).exists(), "a built card is not written");
    let _ = std::fs::remove_dir_all(&dir);
    eprintln!("PASS: identity round trip, files accepted as input");
}

/// One byte through SPI2 by the polled sequence; the byte the flash drove back.
fn polled_byte(b: &mut OsBoard, byte: u8) -> u8 {
    let bus = b.machine().bus_mut(MASTER);
    for (a, v) in [(TWC, 1), (RWC, 1), (TFIFO, u32::from(byte))] {
        bus.write(a, Width::B4, u64::from(v)).unwrap();
    }
    assert_eq!(bus.read(STAT, Width::B4).unwrap() as u32 & STAT_TF, STAT_TF);
    bus.write(STAT, Width::B4, u64::from(STAT_TF)).unwrap();
    bus.read(RFIFO, Width::B4).unwrap() as u8
}

/// One flash command (a selection) through SPI2; what came back.
fn flash_cmd(b: &mut OsBoard, bytes: &[u8]) -> Vec<u8> {
    let w = |b: &mut OsBoard, a: u32, v: u32| {
        b.machine()
            .bus_mut(MASTER)
            .write(a, Width::B4, u64::from(v))
            .unwrap()
    };
    w(b, SLVSEL, 0x2);
    let out = bytes.iter().map(|&x| polled_byte(b, x)).collect();
    w(b, SLVSEL, 0x202);
    out
}

/// SPI2 set up as the bootloader's polled driver does (`devices::spi2`'s tests).
fn spi2_init(b: &mut OsBoard) {
    let bus = b.machine().bus_mut(MASTER);
    for (a, v) in [
        (CLK, 1u32),
        (SLVSEL, 0x202),
        (CTL, 2),
        (TXCTL, 0x10c),
        (RXCTL, 0x8),
        (TXCTL, 0x10d),
        (RXCTL, 0x9),
        (CTL, 3),
    ] {
        bus.write(a, Width::B4, u64::from(v)).unwrap();
    }
}

fn build(file: &BoardFile) -> OsBoard {
    board_from_file(
        file,
        build_core(file.cpu.tier),
        build_core(file.cpu.tier),
        Observers::NONE,
    )
    .expect("board")
}

#[test]
fn programs_erases_and_card_writes_reach_the_files() {
    let Some((images, tools)) = inputs() else {
        eprintln!(
            "SKIPPED: set OPXY_IMAGES to a directory with opxy_flash.bin and blackfin/bin/os.ldr"
        );
        return;
    };
    let dir = scratch("changes");
    let flash_in = std::fs::read(images.join("opxy_flash.bin")).unwrap();
    let card_in = card_file(&images, &dir);
    let text = board_text(&images.join("opxy_flash.bin"), &card_in, &tools, 1);
    let file = BoardFile::parse(&text, &dir).unwrap();
    let mut b = build(&file);
    // The sector to erase: the first of the slot the selector does not select, which holds
    // its stream's first block (not erased), so the erase is visible; the selected slot and
    // the records stay as they were, so the image still passes the board's layout checks.
    let parsed = images::flash::FlashImage::parse(flash_in.clone()).unwrap();
    let other = images::flash::SLOT_OFFSETS[1 - parsed.selector.slot()] as u32;
    assert!(
        flash_in[other as usize..other as usize + 0x1000]
            .iter()
            .any(|&x| x != 0xff),
        "the other slot's first sector holds data"
    );
    let [a2, a1, a0] = [(other >> 16) as u8, (other >> 8) as u8, other as u8];
    spi2_init(&mut b);
    flash_cmd(&mut b, &[0x06]);
    flash_cmd(&mut b, &[0x20, a2, a1, a0]);
    // A program into the erased sector, and one of 00 into a programmed byte of the next.
    flash_cmd(&mut b, &[0x06]);
    flash_cmd(&mut b, &[0x02, a2, a1 + 1, 0x00, 0x5a, 0xa5, 0x0f]);
    let busy = (0x1000..0x2000u32)
        .map(|k| other + k)
        .find(|&o| flash_in[o as usize] != 0xff && flash_in[o as usize] != 0)
        .expect("a programmed byte in the other slot's second sector");
    flash_cmd(&mut b, &[0x06]);
    flash_cmd(
        &mut b,
        &[
            0x02,
            (busy >> 16) as u8,
            (busy >> 8) as u8,
            busy as u8,
            0x00,
        ],
    );
    let mut want = flash_in.clone();
    want[other as usize..other as usize + 0x1000].fill(0xff);
    want[other as usize + 0x100..other as usize + 0x103].copy_from_slice(&[0x5a, 0xa5, 0x0f]);
    want[busy as usize] = 0;
    // Card writes and an erase, in all three partitions.
    {
        let mut c = b.card.borrow_mut();
        c.write(Partition::Boot2, 9, &[0x5a; SECTOR]);
        c.write(Partition::User, 0x10_0000, &[0xc3; 2 * SECTOR]);
        c.erase(Partition::Boot1, 0, 0);
    }
    let card_before = EmmcImage::open(&card_in).unwrap();
    assert_ne!(
        card_before.read_sectors(Partition::Boot1, 0, 1),
        vec![0u8; SECTOR],
        "the active boot partition's header sector is not erased"
    );
    let out = dir.join("out");
    std::fs::create_dir_all(&out).unwrap();
    let os = file.os.clone().unwrap();
    let files = board::os_images::write(&b, &os, &out).unwrap();
    assert_eq!(files, [out.join(FLASH_FILE), out.join(CARD_FILE)]);
    let flash_out = std::fs::read(out.join(FLASH_FILE)).unwrap();
    assert_eq!(flash_out.len(), flash_in.len());
    let diff: Vec<usize> = (0..want.len())
        .filter(|&i| flash_out[i] != want[i])
        .collect();
    assert!(diff.is_empty(), "flash.bin differs at {diff:x?}");
    let card_out = EmmcImage::open(&out.join(CARD_FILE)).unwrap();
    assert_eq!(
        card_out.read_sectors(Partition::Boot2, 9, 1),
        [0x5a; SECTOR]
    );
    assert_eq!(
        card_out.read_sectors(Partition::User, 0x10_0000, 2),
        [0xc3; 2 * SECTOR]
    );
    assert_eq!(card_out.read_sectors(Partition::Boot1, 0, 1), [0; SECTOR]);
    assert_eq!(
        card_out.read_sectors(Partition::Boot1, 1, 4),
        card_before.read_sectors(Partition::Boot1, 1, 4),
        "the sectors around the erase are unchanged"
    );
    // The files as the next board's images: a READ through SPI2 and the card store see them.
    let text = board_text(&out.join(FLASH_FILE), &out.join(CARD_FILE), &tools, 1);
    let file2 = BoardFile::parse(&text, &dir).unwrap();
    let mut b2 = build(&file2);
    assert!(b2.flash.contents() == want, "the next board's flash");
    spi2_init(&mut b2);
    let got = flash_cmd(&mut b2, &[0x03, a2, a1 + 1, 0x00, 0, 0, 0, 0]);
    assert_eq!(got[4..], [0x5a, 0xa5, 0x0f, 0xff]);
    let mut s = vec![0u8; SECTOR];
    b2.card.borrow().read(Partition::Boot2, 9, &mut s);
    assert_eq!(s, [0x5a; SECTOR]);
    assert_eq!(b2.card.borrow().changed_sectors(), 0, "loaded, not written");
    let _ = std::fs::remove_dir_all(&dir);
    eprintln!("PASS: programs, an erase and card writes in flash.bin and card.emmc, read back");
}
