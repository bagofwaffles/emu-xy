//! The two-core OS board from reset.
//!
//! Both cores start from reset on the cpu-bf translator: the master boots the bootloader from
//! the flash dump, the slave in SPI-slave mode; the bootloader reads the OS from the
//! synthesized eMMC through the slave's RSI and the SPI bridge, checks it, releases the slave
//! and streams it the OS. The slave enters `ram_boot` (its hand-over to the ROM's
//! `BootKernel`), starts the OS and its scheduler, and runs `main_init_bfs` as far as
//! `init_blit`, its last boot step (which needs ROM `modff`, the task-level stack on USP, the
//! core timer, `R = Ax.X` sign extension and ROM `strspn`/`strcspn`). The master wins the
//! RELEASE race (which needs the board's fine quantum after bridge activity, `QuantumPolicy`),
//! enters `ram_boot` and its OS runs `main_init_bfm` through `synchronize_clocks` (which needs
//! the SPI RX FIFO to keep words past a DMA program for the next one, and the master's TX DMA
//! to fill the FIFO past `TWC`) to `init_db`, which aborts on this content-less card; the slave
//! is at `init_amp_start` by then. The test runs until both cores are that far and asserts the
//! markers on the way.
//!
//! Needs `$OPXY_IMAGES` (`opxy_flash.bin`, `blackfin/bin/os.ldr`) and the
//! function-name tables beside it (`$OPXY_IMAGES/../tools`); reports itself SKIPPED otherwise.

use board::os::{run_file_until, End, MASTER, SLAVE};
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

fn board_file(images: &Path, tools: &Path) -> BoardFile {
    let text = format!(
        "[images]\nflash = {:?}\n[names]\nfunctions = {:?}\n[cpu]\ntier = \"translator\"\n\
         [os]\nos = {:?}\nfunctions = {:?}\nstall_ms = 1000\n",
        images.join("opxy_flash.bin"),
        tools.join("bootloader/functions.tsv"),
        images.join("blackfin/bin/os.ldr"),
        tools.join("names/functions.tsv"),
    );
    BoardFile::parse(&text, images).expect("board file")
}

#[test]
fn os_board_boots_both_oses_past_synchronize_clocks_to_init_db() {
    let Some((images, tools)) = inputs() else {
        eprintln!(
            "SKIPPED: needs OPXY_IMAGES with opxy_flash.bin, blackfin/bin/os.ldr and ../tools"
        );
        return;
    };
    let file = board_file(&images, &tools);
    let t0 = std::time::Instant::now();
    let (end, board) = run_file_until(
        &file,
        build_core(file.cpu.tier),
        build_core(file.cpu.tier),
        1_200_000_000,
        |m| {
            m[0].steps.iter().any(|(_, s)| s == "init_db")
                && m[1].steps.iter().any(|(_, s)| s == "init_amp_start")
        },
    )
    .expect("board");
    eprintln!("{end:?} after {:?}\n{}", t0.elapsed(), board.report());
    assert_eq!(
        end,
        End::Reached,
        "the master reached init_db, the slave init_amp_start"
    );
    let m = board.marks(MASTER);
    let s = board.marks(SLAVE);
    // the master read the OS image through the bridge (the PINT0 port-B half and the paced
    // DMA's MSIZE packing were the stalls on the way), checked it and released the slave
    for f in ["emmc_read_sectors", "bf_crc32", "spi_bridge_release_slave"] {
        assert!(m.entered(false, f), "master entered {f}");
    }
    // the master's RELEASE completes and it boots its OS (a master stuck in RELEASE makes 3
    // ROM hand-overs and never reaches ram_boot)
    assert!(board.handovers(MASTER) > 3, "the master's ROM hand-overs");
    assert!(m.os_ns.is_some(), "the master entered ram_boot");
    let steps: Vec<&str> = m.steps.iter().map(|(_, n)| n.as_str()).collect();
    assert_eq!(
        steps,
        [
            "main_init",
            "main_init_bfm",
            "init_rtc",
            "init_cdc",
            "init_nordic",
            "synchronize_clocks",
            // synchronize_clocks waits without a timeout for each ClockSync reply, so the
            // steps after it mean the exchange completed
            "init_command_routing",
            "init_leds",
            "init_i2c",
            "init_data",
            "init_tuning",
            "init_db"
        ],
        "the master's OS steps"
    );
    for f in ["spi_bridge_bfs_send", "rsi_read_blocks"] {
        assert!(s.entered(false, f), "slave entered {f}");
    }
    // the slave's OS: ram_boot, then its main task's steps in order
    assert!(s.os_ns.is_some(), "the slave entered ram_boot");
    let steps: Vec<&str> = s.steps.iter().map(|(_, n)| n.as_str()).collect();
    assert_eq!(
        steps,
        [
            "init_command_handler",
            "main_init",
            "main_init_bfs",
            "init_i2c",
            "init_amp",
            "init_amp_request",
            "init_amp_start"
        ],
        "the slave's OS steps"
    );
}

/// The boot-step labels `main_init_bfm` passes to `boot_step_begin`, in order, as far as
/// [`os_board_with_content_runs_both_oses_to_the_first_audio_block`] runs (Firmware
/// Architecture §Boot sequence, master list). The one difference: the list's item 8,
/// `init midi log`, is not called; its call site (0x8c0ba734) is out of line behind
/// `IF !CC JUMP.L` on the byte at 0x8400bc6e (the step does not run, so the byte reads 0). `synchronize clocks`
/// is called twice, the second time after `init controllers`.
const MASTER_LABELS: &[&str] = &[
    "init rtc",
    "init cdc",
    "init nordic",
    "synchronize clocks",
    "init command routing",
    "init log system",
    "init leds",
    "init i2c",
    "init pmic",
    "init filesystem",
    "init data",
    "init engines",
    "init tuning",
    "init db",
    "init user disk",
    "scan presets",
    "init samples",
    "init gui",
    "synchronize cpus",
    "init screens",
    "create controllers",
    "init sequencer",
    "input handler",
    "init usb",
    "init controllers",
    "synchronize clocks",
];

/// The slave's labels (`main_init_bfs`, §Boot sequence slave list; item 4 is three labels).
/// They match the list in order.
const SLAVE_LABELS: &[&str] = &[
    "init filesystem",
    "init command handler",
    "init i2c",
    "init amp",
    "init amp request",
    "init amp start",
    "init codec power",
    "init codec",
    "init audio",
    "init cv",
    "init logging",
    "init engines",
    "init tuning",
    "init blit",
];

/// On `cpu-bf`'s translator, with the factory
/// content on the card, both OSes run their boot steps in the documented order and reach their
/// first audio block, SPORT1's DMA2/DMA3 on the master and SPORT0's DMA0/DMA1 on the slave.
/// About 3.1 s of guest time, a few minutes in release:
/// `OPXY_IMAGES=… cargo test --release -p cli --test m2_os -- --ignored --nocapture`.
#[test]
#[ignore = "minutes of guest boot; run with --ignored in release"]
fn os_board_with_content_runs_both_oses_to_the_first_audio_block() {
    let Some((images, tools)) = inputs() else {
        eprintln!(
            "SKIPPED: needs OPXY_IMAGES with opxy_flash.bin, blackfin/bin/os.ldr and ../tools"
        );
        return;
    };
    let content = images.join("blackfin/content");
    if !content.is_dir() {
        eprintln!("SKIPPED: needs OPXY_IMAGES/blackfin/content");
        return;
    }
    // the fine quantum after bridge
    // activity and no stall stop (the OS settles into loops that enter no new function)
    let text = format!(
        "[images]\nflash = {:?}\n[names]\nfunctions = {:?}\n[cpu]\ntier = \"translator\"\n\
         [os]\nos = {:?}\ncontent = {:?}\nfunctions = {:?}\nstall_ms = 100000\n\
         fine_quantum_ns = 50\n",
        images.join("opxy_flash.bin"),
        tools.join("bootloader/functions.tsv"),
        images.join("blackfin/bin/os.ldr"),
        content,
        tools.join("names/functions.tsv"),
    );
    let file = BoardFile::parse(&text, &images).expect("board file");
    let t0 = std::time::Instant::now();
    let (end, board) = run_file_until(
        &file,
        build_core(file.cpu.tier),
        build_core(file.cpu.tier),
        8_000_000_000,
        |m| {
            m[0].dma(2).is_some()
                && m[0].dma(3).is_some()
                && m[1].dma(0).is_some()
                && m[1].dma(1).is_some()
                && m[0].labels.len() >= MASTER_LABELS.len()
                && m[1].labels.len() >= SLAVE_LABELS.len()
        },
    )
    .expect("board");
    eprintln!("{end:?} after {:?}\n{}", t0.elapsed(), board.report());
    assert_eq!(
        end,
        End::Reached,
        "both cores: first audio block and all boot steps"
    );
    for (core, labels) in [(MASTER, MASTER_LABELS), (SLAVE, SLAVE_LABELS)] {
        let mk = board.marks(core);
        let got: Vec<&str> = mk.labels.iter().map(|(_, l)| l.as_str()).collect();
        assert_eq!(
            got, labels,
            "core {core:?}: boot_step_begin labels in order"
        );
    }
    // the first audio block follows the step that starts the audio path on each core
    for (core, step, channels) in [
        (MASTER, "init controllers", [2, 3]),
        (SLAVE, "init audio", [0, 1]),
    ] {
        let mk = board.marks(core);
        let at = mk.labels.iter().find(|(_, l)| l == step).expect("step").0;
        for ch in channels {
            let (first, _, _) = mk.dma(ch).expect("audio dma");
            assert!(
                first > at,
                "core {core:?}: dma{ch} first block at {first} ns before {step} at {at} ns"
            );
        }
    }
}
