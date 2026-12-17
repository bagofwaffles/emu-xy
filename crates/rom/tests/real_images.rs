//! The boot kernel over the real images, compared with the maintainers'
//! `ldr_unpack.py` unpacking of the same bytes.
//!
//! Needs `OPXY_IMAGES` (the images, CONTRIBUTING.md) and `OPXY_LDR_UNPACK` (the path of
//! `ldr_unpack.py`), and `python3`; each test reports itself SKIPPED otherwise. The script runs
//! as `python3 -I script IN OUTDIR` into a scratch directory under the target directory.
//! Optionally `REF_RUN_DIR` (a run of the "boot" scenario by the reference boot emulator) adds
//! a comparison of the BootKernel model lines with the reference's.
//!
//! Coverage: what is compared is the set of byte ranges the kernel wrote (it must equal the
//! union of `ldr_unpack.py`'s regions for that stream, so a stray write fails), the contents of
//! every region, the entry point (the stream's FINAL block address) and the block count.

mod common;

use bus::SystemBus;
use common::*;
use cpu_api::{Budget, Bus, Cpu, Exit, HaltReason, Regs, Width};
use rom::{
    Outcome, QueueLink, RomCore, RomModel, ENTRY_BOOT, ENTRY_BOOT_KERNEL, ENTRY_RESET, RCU0_SVECT0,
    RESUME,
};
use std::cell::RefCell;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::rc::Rc;

const FULL_DDR: u32 = 0x1000_0000;

struct Env {
    images: PathBuf,
    unpack: PathBuf,
}

fn env(test: &str) -> Option<Env> {
    let images = env_dir("OPXY_IMAGES");
    let unpack = env_dir("OPXY_LDR_UNPACK");
    let python = Command::new("python3")
        .arg("-I")
        .arg("-c")
        .arg("pass")
        .status();
    match (images, unpack, python) {
        (Some(images), Some(unpack), Ok(s)) if s.success() => Some(Env { images, unpack }),
        _ => {
            eprintln!("SKIPPED {test}: needs OPXY_IMAGES, OPXY_LDR_UNPACK and python3");
            None
        }
    }
}

/// One block as `ldr_unpack.py` lists it.
#[derive(Clone, Debug)]
struct Block {
    idx: usize,
    stream: u32,
    off: u32,
    flags: String,
    addr: u32,
    count: u32,
}

/// One merged region of a stream.
#[derive(Clone, Debug)]
struct Region {
    stream: u32,
    addr: u32,
    data: Vec<u8>,
}

struct Unpacked {
    dir: PathBuf,
    blocks: Vec<Block>,
    regions: Vec<Region>,
}

fn hex(s: &str) -> u32 {
    u32::from_str_radix(s.trim_start_matches("0x"), 16).unwrap()
}

fn unpack(e: &Env, input: &Path, name: &str) -> Unpacked {
    let dir = PathBuf::from(env!("CARGO_TARGET_TMPDIR")).join(format!("ldr_unpack_{name}"));
    let _ = std::fs::remove_dir_all(&dir);
    let out = Command::new("python3")
        .arg("-I")
        .arg(&e.unpack)
        .arg(input)
        .arg(&dir)
        .output()
        .expect("python3 runs");
    assert!(
        out.status.success(),
        "ldr_unpack.py failed: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    let text = String::from_utf8(out.stdout).unwrap();
    let mut blocks = Vec::new();
    for line in text.lines() {
        let t = line.trim_start();
        if !t.starts_with('s') || !t.contains(" @0x") {
            continue;
        }
        let f: Vec<&str> = t.split_whitespace().collect();
        let kv = |k: &str| {
            hex(f
                .iter()
                .find(|x| x.starts_with(k))
                .unwrap()
                .split('=')
                .nth(1)
                .unwrap())
        };
        blocks.push(Block {
            idx: blocks.len(),
            stream: f[0][1..].parse().unwrap(),
            off: hex(&f[1][1..]),
            flags: f[2].to_string(),
            addr: kv("addr="),
            count: kv("count="),
        });
    }
    let mut regions = Vec::new();
    for line in std::fs::read_to_string(dir.join("regions.tsv"))
        .unwrap()
        .lines()
    {
        let f: Vec<&str> = line.split('\t').collect();
        let file = Path::new(f[2]);
        let stem = file.file_name().unwrap().to_str().unwrap();
        let stream = stem[1..stem.find('_').unwrap()].parse().unwrap();
        regions.push(Region {
            stream,
            addr: hex(f[0]),
            data: std::fs::read(file).unwrap(),
        });
    }
    Unpacked {
        dir,
        blocks,
        regions,
    }
}

fn merged(mut v: Vec<(u64, u64)>) -> Vec<(u64, u64)> {
    v.sort();
    let mut out: Vec<(u64, u64)> = Vec::new();
    for (s, e) in v {
        if e == s {
            continue;
        }
        match out.last_mut() {
            Some(last) if s <= last.1 => last.1 = last.1.max(e),
            _ => out.push((s, e)),
        }
    }
    out
}

/// Every region of `stream` is in memory, and the kernel wrote exactly their union.
fn compare(bus: &SystemBus, u: &Unpacked, stream: u32, written: &[(u32, u32)]) -> usize {
    let regions: Vec<&Region> = u.regions.iter().filter(|r| r.stream == stream).collect();
    assert!(!regions.is_empty());
    let mut bytes = 0;
    for r in &regions {
        let got = bus.memory(r.addr, r.data.len()).expect("mapped");
        if got != r.data.as_slice() {
            let i = got.iter().zip(&r.data).position(|(a, b)| a != b).unwrap();
            panic!("region {:08x}: differs at +{i:x}", r.addr);
        }
        bytes += r.data.len();
    }
    let want = merged(
        regions
            .iter()
            .map(|r| (u64::from(r.addr), u64::from(r.addr) + r.data.len() as u64))
            .collect(),
    );
    let got = merged(
        written
            .iter()
            .map(|&(a, n)| (u64::from(a), u64::from(a) + u64::from(n)))
            .collect(),
    );
    assert_eq!(got, want, "written ranges vs ldr_unpack.py's regions");
    bytes
}

fn final_addr(u: &Unpacked, stream: u32) -> u32 {
    u.blocks
        .iter()
        .find(|b| b.stream == stream && b.flags.contains("FINAL"))
        .unwrap()
        .addr
}

fn block_count(u: &Unpacked, stream: u32) -> usize {
    u.blocks.iter().filter(|b| b.stream == stream).count()
}

fn done_line(lines: &[String]) -> String {
    lines
        .iter()
        .rev()
        .find(|l| l.starts_with("bootkernel done"))
        .cloned()
        .unwrap()
}

#[test]
fn master_reset_boots_spiboot_from_the_flash_window() {
    let Some(e) = env("master_reset_boots_spiboot_from_the_flash_window") else {
        return;
    };
    let flash_path = e.images.join("opxy_flash.bin");
    let flash = std::fs::read(&flash_path).unwrap();
    let u = unpack(&e, &flash_path, "flash");
    let (mut bus, trace) = bus_with(flash, 0x100, 0x1000);
    let mut regs = Regs::reset(ENTRY_RESET);
    let mut m = RomModel::new();
    assert_eq!(m.service_regs(&mut regs, &mut bus), Outcome::Continue);
    assert_eq!(regs.pc, final_addr(&u, 0));
    assert_eq!(
        bus.backing(RCU0_SVECT0, Width::B4),
        u64::from(final_addr(&u, 0))
    );
    let bytes = compare(&bus, &u, 0, &m.take_written());
    assert_eq!(
        done_line(&trace.lines()),
        format!(
            "bootkernel done, {} blocks, start {:08x}",
            block_count(&u, 0),
            final_addr(&u, 0)
        )
    );
    eprintln!(
        "spiboot: {} blocks, {bytes} bytes in {} regions identical; entry {:08x}",
        block_count(&u, 0),
        u.regions.iter().filter(|r| r.stream == 0).count(),
        regs.pc
    );
}

/// The stream that starts at `off` in the flash.
fn stream_at(u: &Unpacked, off: u32) -> u32 {
    u.blocks.iter().find(|b| b.off == off).unwrap().stream
}

fn check_init_stage(bus: &SystemBus, u: &Unpacked, stream: u32) -> usize {
    let mut n = 0;
    for b in u
        .blocks
        .iter()
        .filter(|b| b.stream == stream)
        .take_while(|b| !b.flags.contains("INIT"))
    {
        if b.count == 0 || b.flags.contains("IGNORE") {
            continue;
        }
        let file = u.dir.join(format!("{:03}_{:08x}.bin", b.idx, b.addr));
        let data = std::fs::read(file).unwrap();
        assert_eq!(bus.memory(b.addr, data.len()).unwrap(), data.as_slice());
        n += 1;
    }
    n
}

fn slot_via_adi_rom_boot(e: &Env, slot: u32) {
    let flash_path = e.images.join("opxy_flash.bin");
    let flash = std::fs::read(&flash_path).unwrap();
    let u = unpack(e, &flash_path, &format!("flash_{slot:x}"));
    let s = stream_at(&u, slot);
    let (mut bus, trace) = bus_with(flash, 0x100, FULL_DDR);
    let mut regs = Regs::reset(ENTRY_BOOT);
    regs.sp = 0x11b0_1000;
    bus.write(regs.sp + 12, Width::B4, 0).unwrap();
    bus.write(regs.sp + 16, Width::B4, 0x207).unwrap();
    regs.r[0] = rom::FLASH_WINDOW + slot;
    let mut m = RomModel::new();
    assert_eq!(m.service_regs(&mut regs, &mut bus), Outcome::Continue);
    // Suspended in the INIT block's call.
    let init = u
        .blocks
        .iter()
        .find(|b| b.stream == s && b.flags.contains("INIT"))
        .unwrap();
    assert_eq!(regs.pc, init.addr);
    assert_eq!(regs.rets, RESUME);
    assert_eq!(regs.sp, rom::ROM_STACK_TOP);
    let init_blocks = check_init_stage(&bus, &u, s);
    // Resume without executing it.
    regs.pc = regs.rets;
    assert_eq!(m.service_regs(&mut regs, &mut bus), Outcome::Continue);
    assert_eq!(regs.pc, final_addr(&u, s));
    let bytes = compare(&bus, &u, s, &m.take_written());
    assert_eq!(
        done_line(&trace.lines()),
        format!(
            "bootkernel done, {} blocks, start {:08x}",
            block_count(&u, s),
            final_addr(&u, s)
        )
    );
    eprintln!(
        "slot {slot:#x} via adi_rom_Boot 0x207: INIT at {:08x} after {init_blocks} blocks; {} \
         blocks, {bytes} bytes identical; entry {:08x}",
        init.addr,
        block_count(&u, s),
        regs.pc
    );
}

#[test]
fn bootloader_slot_1_via_adi_rom_boot_207() {
    if let Some(e) = env("bootloader_slot_1_via_adi_rom_boot_207") {
        slot_via_adi_rom_boot(&e, 0x88000);
    }
}

#[test]
fn bootloader_slot_0_via_adi_rom_boot_207() {
    if let Some(e) = env("bootloader_slot_0_via_adi_rom_boot_207") {
        slot_via_adi_rom_boot(&e, 0x10000);
    }
}

/// The slave boots slot 1 from the master's pieces (SPICMD, then header, payload in 1 KB pieces,
/// FILL headers only), as `boot_bfs_send_block` sends them.
#[test]
fn slave_boots_slot_1_from_the_masters_stream() {
    let Some(e) = env("slave_boots_slot_1_from_the_masters_stream") else {
        return;
    };
    let flash_path = e.images.join("opxy_flash.bin");
    let flash = std::fs::read(&flash_path).unwrap();
    let u = unpack(&e, &flash_path, "flash_slave");
    let s = stream_at(&u, 0x88000);
    // SPICMD 0x03 first (HRM 36-27, Table 36-24; `boot_bfs_from_spi_flash`).
    let mut pieces: Vec<Vec<u8>> = vec![vec![0x03]];
    for b in u.blocks.iter().filter(|b| b.stream == s) {
        let o = b.off as usize;
        pieces.push(flash[o..o + 16].to_vec());
        if !b.flags.contains("FILL") {
            let p = &flash[o + 16..o + 16 + b.count as usize];
            pieces.extend(p.chunks(1024).map(|c| c.to_vec()));
        }
    }
    let (mut bus, trace) = bus_with(Vec::new(), 0x200, FULL_DDR);
    let link = Rc::new(RefCell::new(QueueLink::new()));
    let mut m = RomModel::new().with_link(Box::new(link.clone()));
    let mut regs = Regs::reset(ENTRY_RESET);
    let mut it = pieces.iter();
    let mut inits = 0;
    loop {
        match m.service_regs(&mut regs, &mut bus) {
            Outcome::Wait => link
                .borrow_mut()
                .push(it.next().expect("stream ended early")),
            Outcome::Continue if regs.rets == RESUME && in_l1i(regs.pc) && m.kernel_active() => {
                inits += 1;
                regs.pc = regs.rets;
            }
            Outcome::Continue => break,
            Outcome::Stop(x) => panic!("{x}"),
        }
    }
    assert_eq!(inits, 1);
    assert!(it.next().is_none());
    assert_eq!(regs.pc, final_addr(&u, s));
    let bytes = compare(&bus, &u, s, &m.take_written());
    assert_eq!(link.borrow().ready_history, [true, false, true, false]);
    assert!(done_line(&trace.lines()).starts_with("bootkernel done"));
    eprintln!(
        "slave: slot 1 in {} pieces, {} blocks, {bytes} bytes identical",
        pieces.len(),
        block_count(&u, s)
    );
}

fn in_l1i(a: u32) -> bool {
    (0x11a0_0000..0x11a1_0000).contains(&a)
}

/// The OS through `adi_rom_BootKernel` and a load hook that copies from the LDR staged at
/// `0x8a000000`, as the bootloader's `ram_boot` and `ram_boot_load_hook` do,
/// with the config at the bootloader's `0x88a34aec`.
#[test]
fn os_through_boot_kernel_and_a_load_hook() {
    let Some(e) = env("os_through_boot_kernel_and_a_load_hook") else {
        return;
    };
    const CFG: u32 = 0x88a3_4aec;
    const HDR: u32 = 0x88a3_4d50;
    const STAGE: u32 = 0x8a00_0000;
    let os_path = e.images.join("blackfin/bin/os.ldr");
    let os = std::fs::read(&os_path).unwrap();
    let u = unpack(&e, &os_path, "os");
    let (mut bus, trace) = bus_with(Vec::new(), 0x100, FULL_DDR);
    bus.load(STAGE, &os).unwrap();
    let stream_end = os.len() as u32;
    let hook_calls = Rc::new(RefCell::new(0u32));
    let hc = hook_calls.clone();
    let cpu = GuestCpu::new(true)
        .func(0x88a0_0000, |regs, bus| {
            for i in (0..600).step_by(4) {
                bus.write(CFG + i, Width::B4, 0).unwrap();
            }
            bus.write(CFG + 0x7c, Width::B4, u64::from(HDR)).unwrap();
            bus.write(CFG + 0xc0, Width::B4, 0x88a0_1000).unwrap();
            regs.r[0] = CFG;
            regs.rets = 0x88a0_0004;
            regs.pc = ENTRY_BOOT_KERNEL;
            GuestRet::Continue
        })
        .func(0x88a0_1000, move |regs, bus| {
            *hc.borrow_mut() += 1;
            let cfg = regs.r[0];
            let src = bus.read(cfg, Width::B4).unwrap() as u32;
            let dst = bus.read(cfg + 4, Width::B4).unwrap() as u32;
            let n = bus.read(cfg + 8, Width::B4).unwrap() as u32;
            for i in 0..n {
                let b = bus.read(STAGE + src + i, Width::B1).unwrap();
                bus.write(dst + i, Width::B1, b).unwrap();
            }
            bus.write(cfg, Width::B4, u64::from(src + n)).unwrap();
            GuestRet::Rts
        })
        .func(0x88a0_0004, move |regs, _| {
            assert_eq!(
                regs.r[0], stream_end,
                "HRM 36-64: the byte after the stream"
            );
            GuestRet::Halt
        });
    let invalidated = cpu.invalidated.clone();
    let mut core = RomCore::new(Box::new(cpu), RomModel::new());
    core.reset(0x88a0_0000);
    let (_, exit) = core.run(&mut bus, Budget::cycles(1 << 40));
    assert_eq!(exit, Exit::Halt(HaltReason::ScriptEnd));
    assert_eq!(
        bus.backing(RCU0_SVECT0, Width::B4),
        u64::from(final_addr(&u, 0))
    );
    // The hook wrote the payloads, the kernel the FILL blocks: compare contents only, and the
    // FILL ranges the kernel reports.
    let mut bytes = 0;
    for r in u.regions.iter().filter(|r| r.stream == 0) {
        assert_eq!(
            bus.memory(r.addr, r.data.len()).unwrap(),
            r.data.as_slice(),
            "{:08x}",
            r.addr
        );
        bytes += r.data.len();
    }
    let fills: Vec<(u32, u32)> = u
        .blocks
        .iter()
        .filter(|b| b.flags.contains("FILL") && b.count > 0)
        .map(|b| (b.addr, b.count))
        .collect();
    // `RomCore` drains the model's record into the core's `invalidate` after every service,
    // so the kernel's FILL ranges are checked where they arrive. Nothing is left
    // undrained.
    assert_eq!(*invalidated.borrow(), fills);
    assert!(core.model_mut().take_written().is_empty());
    let payloads = u
        .blocks
        .iter()
        .filter(|b| !b.flags.contains("FILL") && !b.flags.contains("IGNORE") && b.count > 0)
        .count() as u32;
    assert_eq!(*hook_calls.borrow(), u.blocks.len() as u32 + payloads);
    let ours: Vec<String> = trace
        .lines()
        .into_iter()
        .filter(|l| l.starts_with("bootkernel"))
        .collect();
    assert_eq!(ours.len(), u.blocks.len() + 2);
    eprintln!(
        "os.ldr via BootKernel: {} blocks, {} hook calls, {bytes} bytes identical",
        u.blocks.len(),
        hook_calls.borrow()
    );
    // The reference's own lines for the same call, if a "boot" scenario run is available.
    match env_dir("REF_RUN_DIR") {
        Some(d) if d.join("mmr.log").is_file() => {
            use std::io::BufRead;
            let f = std::io::BufReader::new(std::fs::File::open(d.join("mmr.log")).unwrap());
            let theirs: Vec<String> = f
                .lines()
                .map(|l| l.unwrap())
                .filter(|l| l.starts_with("bootkernel"))
                .collect();
            assert_eq!(ours, theirs, "bootkernel lines vs the reference");
            eprintln!(
                "bootkernel lines identical to the reference's ({} lines)",
                theirs.len()
            );
        }
        _ => eprintln!("SKIPPED reference line comparison: REF_RUN_DIR not set"),
    }
}

/// Negative controls for the comparison above: a flipped payload byte and a stray write are
/// both caught.
#[test]
fn the_comparison_catches_a_corrupt_byte_and_a_stray_write() {
    let Some(e) = env("the_comparison_catches_a_corrupt_byte_and_a_stray_write") else {
        return;
    };
    let flash_path = e.images.join("opxy_flash.bin");
    let flash = std::fs::read(&flash_path).unwrap();
    let u = unpack(&e, &flash_path, "flash_ctl");
    let boot = |flash: Vec<u8>| {
        let (mut bus, _t) = bus_with(flash, 0x100, 0x1000);
        let mut regs = Regs::reset(ENTRY_RESET);
        let mut m = RomModel::new();
        assert_eq!(m.service_regs(&mut regs, &mut bus), Outcome::Continue);
        (bus, m.take_written())
    };
    // A payload byte of spiboot's second block (the header checksum does not cover payloads).
    let b = &u.blocks[1];
    assert!(b.count > 0 && b.stream == 0);
    let mut bad = flash.clone();
    bad[b.off as usize + 16] ^= 0x01;
    let (bus, written) = boot(bad);
    let r = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        compare(&bus, &u, 0, &written)
    }));
    assert!(r.is_err(), "a corrupt byte went unnoticed");
    let (bus, mut written) = boot(flash);
    written.push((0x0800_f000, 4));
    let r = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        compare(&bus, &u, 0, &written)
    }));
    assert!(r.is_err(), "a stray write went unnoticed");
}
