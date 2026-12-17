//! Boot kernel and dispatch tests on synthetic LDR streams built here.

mod common;

use common::*;
use cpu_api::null::{NullCpu, Op as NOp};
use cpu_api::{Budget, Bus, Cpu, Exit, HaltReason, Regs, TrapSlot, Traps, Width};
use rom::ldr::{flags::*, BlockHeader, LdrError};
use rom::{
    Outcome, QueueLink, RomCore, RomModel, StopReason, ENTRY_BOOT, ENTRY_BOOT_KERNEL, ENTRY_RESET,
    RCU0_SVECT0, RESUME, ROM_BASE, ROM_END, ROM_STACK_TOP,
};
use std::cell::RefCell;
use std::rc::Rc;

fn code_of(b: &[u8]) -> u32 {
    u32::from_le_bytes([b[0], b[1], b[2], b[3]])
}

fn no_access_lines(lines: &[String]) {
    for l in lines {
        assert!(
            !l.starts_with("r ") && !l.starts_with("w "),
            "the model made a traced access: {l}"
        );
    }
}

#[test]
fn reset_master_boots_the_window_from_offset_0() {
    let first = blk(FIRST | IGNORE, 0x11a0_0000, 0x1234, &[]);
    let code = pattern(13, 1);
    let b1 = blk(0, 0x1180_0000, 0, &code);
    let f = fill_blk(0x1180_0100, 10, 0x1122_3344);
    let l2 = pattern(0x500, 3);
    let b2 = blk(0, 0x0800_0000, 0, &l2);
    let fin = blk(FINAL, 0x11a0_0000, 0, &[]);
    let stream = [first.clone(), b1.clone(), f.clone(), b2, fin.clone()].concat();
    let (mut bus, trace) = bus_with(stream, 0x100, 0x1000);
    let mut regs = Regs::reset(ENTRY_RESET);
    let mut m = RomModel::new();
    assert_eq!(m.service_regs(&mut regs, &mut bus), Outcome::Continue);
    assert_eq!(regs.pc, 0x11a0_0000);
    assert_eq!(regs.sp, ROM_STACK_TOP);
    assert_eq!(regs.ipend, 2);
    assert_eq!(bus.backing(RCU0_SVECT0, Width::B4), 0x11a0_0000);
    assert_eq!(mem(&bus, 0x1180_0000, 13), code);
    assert_eq!(
        mem(&bus, 0x1180_0100, 11),
        [0x44, 0x33, 0x22, 0x11, 0x44, 0x33, 0x22, 0x11, 0x44, 0x33, 0]
    );
    assert_eq!(mem(&bus, 0x0800_0000, 0x500), l2);
    assert_eq!(
        m.take_written(),
        vec![(0x1180_0000, 13), (0x1180_0100, 10), (0x0800_0000, 0x500)]
    );
    assert!(!m.kernel_active());
    let lines = trace.lines();
    no_access_lines(&lines);
    assert_eq!(lines[0], "rom reset bmode 1");
    assert_eq!(
        lines[1],
        "rom spi2 memory-mapped ctl 80000003 mmrdh 00000303"
    );
    assert_eq!(
        lines[2],
        format!("bootkernel block {:08x} 11a00000 0 1234", code_of(&first))
    );
    assert_eq!(
        lines[4],
        format!("bootkernel block {:08x} 11800100 a 11223344", code_of(&f))
    );
    assert_eq!(lines[7], "bootkernel done, 5 blocks, start 11a00000");
    assert_eq!(lines.len(), 8);
    // SPI2 was put in memory-mapped mode (backing store, untraced).
    assert_eq!(bus.backing(0x2005_7004, Width::B4), 0x8000_0003);
    assert_eq!(bus.backing(0x2005_7060, Width::B4), 0x303);
}

#[test]
fn ignore_payload_is_skipped_and_the_stream_stays_in_step() {
    let stream = [
        blk(IGNORE, 0x1180_0000, 0, &[0xee; 8]),
        blk(0, 0x1180_0020, 0, &[1, 2, 3, 4]),
        blk(FINAL, 0x11a0_0000, 0, &[]),
    ]
    .concat();
    let (mut bus, _t) = bus_with(stream, 0x100, 0x1000);
    let mut regs = Regs::reset(ENTRY_RESET);
    let mut m = RomModel::new();
    assert_eq!(m.service_regs(&mut regs, &mut bus), Outcome::Continue);
    assert_eq!(mem(&bus, 0x1180_0000, 8), [0; 8]);
    assert_eq!(mem(&bus, 0x1180_0020, 4), [1, 2, 3, 4]);
}

#[test]
fn bad_streams_and_entries_stop_with_a_reason() {
    let stop = |stream: Vec<u8>, stat: u32, pc: u32| -> StopReason {
        let (mut bus, _t) = bus_with(stream, stat, 0x1000);
        let mut regs = Regs::reset(pc);
        match RomModel::new().service_regs(&mut regs, &mut bus) {
            Outcome::Stop(s) => {
                assert_eq!(s.pc, pc);
                s.reason
            }
            o => panic!("expected a stop, got {o:?}"),
        }
    };
    let mut bad = blk(0, 0x1180_0000, 0, &[1, 2, 3, 4]);
    bad[4] ^= 0x10;
    assert!(matches!(
        stop(bad, 0x100, ENTRY_RESET),
        StopReason::Ldr(LdrError::Checksum { .. })
    ));
    let q = BlockHeader::encode(QUICKBOOT | 4, 0x1180_0000, 0, 0).to_vec();
    assert!(matches!(
        stop(q, 0x100, ENTRY_RESET),
        StopReason::Ldr(LdrError::Unsupported { .. })
    ));
    let fin = blk(FINAL, 0x11a0_0000, 0, &[]);
    assert_eq!(
        stop(fin.clone(), 0x300, ENTRY_RESET),
        StopReason::BootMode(3)
    );
    assert_eq!(
        stop(fin.clone(), 0x000, ENTRY_RESET),
        StopReason::BootMode(0)
    );
    assert_eq!(
        stop(fin.clone(), 0x200, ENTRY_RESET),
        StopReason::NoSlaveLink
    );
    assert_eq!(stop(fin.clone(), 0x100, RESUME), StopReason::NoKernel);
    // (an unmodelled routine stopped here too until loose-ends modelled the last one,
    // 0x04021310; `tests/routines.rs` asserts the table has none)
    assert_eq!(stop(fin, 0x100, 0x0400_1234), StopReason::UnknownEntry);
    // Reading past the end of the window faults.
    let short = blk(0, 0x1180_0000, 0, &[1, 2, 3, 4]);
    assert!(matches!(
        stop(short, 0x100, ENTRY_RESET),
        StopReason::Bus(_)
    ));
}

/// The scenario of spiboot's `adi_rom_Boot(0x40000000 + slot, 0, 0, NULL, 0x207)` on a slot
/// holding an INIT stage: the INIT block is called with the ROM's stack and returns to the
/// kernel, a later block overwrites what INIT saw, FINAL starts the application at the reset
/// level.
/// The scenario; with `debug`, a `Debug` trap at `adi_rom_Boot`'s entry first. The registers
/// at the end.
fn boot_207_scenario(trap: bool, debug: bool) -> Regs {
    let slot = [
        blk(FIRST | IGNORE, 0x11a0_0000, 0x40, &[]),
        blk(0, 0x1180_0000, 0, &[1, 2, 3, 4]),
        blk(INIT, 0x11a0_0100, 0, &[]),
        blk(0, 0x1180_0000, 0, &[9, 9, 9, 9]),
        blk(FINAL, 0x11a0_0000, 0, &[]),
    ]
    .concat();
    let mut flash = vec![0xff; 0x1000];
    flash.extend_from_slice(&slot);
    let (mut bus, trace) = bus_with(flash, 0x100, 0x1000);
    let seen = Rc::new(RefCell::new(Vec::<String>::new()));
    let (s1, s2) = (seen.clone(), seen.clone());
    let cpu = GuestCpu::new(trap)
        .func(0x11a0_0800, |regs, bus| {
            // spiboot: adi_rom_Boot(0x40001000, 0, 0, NULL, 0x207)
            bus.write(regs.sp + 12, Width::B4, 0).unwrap();
            bus.write(regs.sp + 16, Width::B4, 0x207).unwrap();
            regs.r[0] = 0x4000_1000;
            regs.r[1] = 0;
            regs.r[2] = 0;
            regs.rets = 0x11a0_0804;
            regs.pc = ENTRY_BOOT;
            GuestRet::Continue
        })
        .func(0x11a0_0100, move |regs, bus| {
            let v = bus.read(0x1180_0000, Width::B4).unwrap();
            s1.borrow_mut().push(format!(
                "init sp {:08x} r0 {:x} rets {:08x} saw {v:08x}",
                regs.sp, regs.r[0], regs.rets
            ));
            regs.r[0] = 0xdead;
            regs.r[1] = 0xbeef;
            regs.p[0] = 0x1234;
            GuestRet::Rts
        })
        .func(0x11a0_0000, move |regs, _bus| {
            s2.borrow_mut().push(format!(
                "start sp {:08x} ipend {:x} imask {:x}",
                regs.sp, regs.ipend, regs.imask
            ));
            GuestRet::Halt
        });
    let calls = cpu.calls.clone();
    let mut core = RomCore::new(Box::new(cpu), RomModel::new());
    assert_eq!(core.has_traps(), trap);
    core.reset(0x11a0_0800);
    core.regs_mut().sp = 0x11b0_1000;
    core.regs_mut().ipend = 0x8000; // spiboot runs at IVG15
    core.regs_mut().imask = 0x8800;
    if debug {
        // (`docs/gdb.md`): the Rom slot is the adaptor's, Debug is forwarded;
        // a Debug trap at a ROM entry is reported once, then the next run services the model.
        let entry = Traps::addrs([ENTRY_BOOT]);
        assert!(
            !core.set_traps(TrapSlot::Rom, Traps::range(0, 4)),
            "Rom refused"
        );
        assert_eq!(core.traps(TrapSlot::Rom), &Traps::range(ROM_BASE, ROM_END));
        assert!(
            core.set_traps(TrapSlot::Debug, entry.clone()),
            "Debug forwarded"
        );
        assert_eq!(core.inner().traps(TrapSlot::Debug), &entry);
        let (_, exit) = core.run(&mut bus, Budget::cycles(1000));
        assert_eq!(exit, Exit::Breakpoint(ENTRY_BOOT), "reported");
        assert_eq!(core.regs().pc, ENTRY_BOOT);
        assert_eq!(*calls.borrow(), [0x11a0_0800]);
        assert_eq!(core.instructions(), Some(1), "nothing serviced yet");
    }
    let (_, exit) = core.run(&mut bus, Budget::cycles(1000));
    assert_eq!(exit, Exit::Halt(HaltReason::ScriptEnd));
    assert_eq!(*calls.borrow(), [0x11a0_0800, 0x11a0_0100, 0x11a0_0000]);
    assert_eq!(
        *seen.borrow(),
        [
            "init sp 11b01ff0 r0 0 rets 0407fff0 saw 04030201",
            // adi_rom_Boot leaves the caller's CEC state at FINAL (HRM 36-60, 36-4)
            "start sp 11b01ff0 ipend 8000 imask 8800",
        ]
    );
    assert_eq!(mem(&bus, 0x1180_0000, 4), [9, 9, 9, 9]);
    assert_eq!(bus.backing(RCU0_SVECT0, Width::B4), 0x11a0_0000);
    let lines = trace.lines();
    no_access_lines(&lines);
    assert_eq!(
        lines[0],
        "rom boot 40001000 flags 0 blocks 0 hook 00000000 command 207"
    );
    assert!(lines.contains(&"bootkernel init call 11a00100".to_string()));
    assert_eq!(
        lines.last().unwrap(),
        "bootkernel done, 5 blocks, start 11a00000"
    );
    core.regs().clone()
}

#[test]
fn boot_207_with_init_block_trapping_core() {
    boot_207_scenario(true, false);
}

#[test]
fn boot_207_with_init_block_single_stepped_core() {
    boot_207_scenario(false, false);
}

#[test]
fn a_debug_trap_at_a_rom_entry_is_reported_once_then_serviced() {
    assert_eq!(
        boot_207_scenario(true, true),
        boot_207_scenario(true, false)
    );
}

#[test]
fn adi_rom_boot_refuses_other_commands() {
    let (mut bus, _t) = bus_with(blk(FINAL, 0x11a0_0000, 0, &[]), 0x100, 0x1000);
    let mut regs = Regs::reset(ENTRY_BOOT);
    regs.sp = 0x11b0_1000;
    bus.write(regs.sp + 16, Width::B4, 0x107).unwrap();
    regs.r[0] = 0x4000_0000;
    match RomModel::new().service_regs(&mut regs, &mut bus) {
        Outcome::Stop(s) => assert!(matches!(s.reason, StopReason::Unsupported(_))),
        o => panic!("{o:?}"),
    }
}

/// `adi_rom_Boot` over MDMA0 as the caller left it (HRM Table 36-19, p. 36-17; p. 36-19 "uses the
/// MDMA channels"). `// observed:` waffle-boot on a real unit, 2026-11-06, one case: left set up
/// towards the panel's SMC bank (here as that image was seen to leave it: stopped, CFG 0,
/// the start address, count and modify of its last frame) the call stopped inside the ROM with
/// DMA17 in error at that bank; with start address, count and modify written 0 it went on.
#[test]
fn adi_rom_boot_stops_on_mdma0_left_towards_the_smc_bank() {
    const DMA16: u32 = 0x2008_c000;
    const DMA17: u32 = 0x2008_d000;
    const FB: u32 = 0x8fe0_0000;
    let boot = |src: u32, dst: u32| {
        let slot = [
            blk(FIRST | IGNORE, 0x11a0_0000, 0, &[]),
            blk(FINAL, 0x11a0_0000, 0, &[]),
        ]
        .concat();
        let (mut bus, trace) = bus_with(slot, 0x100, 0x1000);
        for (base, addr, xmod) in [(DMA16, src, 1), (DMA17, dst, 0)] {
            bus.mmr_init(base + 0x04, addr);
            bus.mmr_init(base + 0x0c, if addr == 0 { 0 } else { 0x3_4800 });
            bus.mmr_init(base + 0x10, if addr == 0 { 0 } else { xmod });
        }
        let mut regs = Regs::reset(ENTRY_BOOT);
        regs.sp = 0x11b0_1000;
        bus.write(regs.sp + 16, Width::B4, 0x207).unwrap();
        regs.r[0] = 0x4000_0000;
        let out = RomModel::new().service_regs(&mut regs, &mut bus);
        (out, regs.pc, trace.lines())
    };
    let (out, _, lines) = boot(FB, 0x7000_0000);
    match out {
        Outcome::Stop(s) => {
            assert_eq!(s.pc, ENTRY_BOOT, "in the ROM");
            match s.reason {
                StopReason::DmaError(text) => {
                    assert!(text.contains("DMA17"), "{text}");
                    assert!(text.contains("70000000"), "{text}");
                }
                r => panic!("{r:?}"),
            }
        }
        o => panic!("{o:?}"),
    }
    assert!(
        lines.iter().any(|l| l.starts_with("rom boot dma17 error")),
        "{lines:?}"
    );
    // The fix the unit took, the start address, count and modify written 0.
    let (out, pc, _) = boot(0, 0);
    assert_eq!((out, pc), (Outcome::Continue, 0x11a0_0000));
    // Assumed: a left-over destination in memory is not the error; the unit shows only the bank.
    let (out, pc, _) = boot(FB, 0x0800_0000);
    assert_eq!((out, pc), (Outcome::Continue, 0x11a0_0000));
}

/// R0 when `adi_rom_BootKernel` returns: HRM 36-64, "Pointer containing the address of the byte
/// immediately following the end of the boot stream", here `pSource` as the load hook left it.
/// `// observed:` waffle-boot on a real unit, 2026-11-06 (one run of one build): R0 read
/// `0x000900D8` after a load that went through, with a hook keeping `pSource` as an offset from
/// 0, as this one does, and the stream was 590,040 (`0x900D8`) bytes long. Another stream gives
/// another value. A load that ended early is not known.
#[test]
fn boot_kernel_returns_the_end_of_the_stream_in_r0() {
    const CFG: u32 = 0x0800_1000;
    const HDR: u32 = 0x0800_1300;
    const IMG: u32 = 0x8000_0000;
    const SAMPLE: u32 = 0x0009_00d8;
    for (name, end, base) in [("the sample", SAMPLE, 0), ("short", 0x130, 0x4000)] {
        // A FIRST block, a payload the kernel skips, then FINAL: 3 headers, the rest payload.
        let image = [
            blk(FIRST | IGNORE, 0x11a0_0000, end - 0x20, &[]),
            blk(IGNORE, 0x0800_2000, 0, &vec![0x5a; (end - 0x30) as usize]),
            blk(FINAL, 0x11a0_0000, 0, &[]),
        ]
        .concat();
        assert_eq!(image.len() as u32, end, "{name}");
        let (mut bus, _) = bus_with(Vec::new(), 0x100, 0x10_0000);
        bus.load(IMG, &image).unwrap();
        let seen = Rc::new(RefCell::new(None));
        let got = seen.clone();
        let cpu = GuestCpu::new(true)
            .func(0x11a0_e000, move |regs, bus| {
                for i in (0..600).step_by(4) {
                    bus.write(CFG + i, Width::B4, 0).unwrap();
                }
                bus.write(CFG, Width::B4, u64::from(base)).unwrap();
                bus.write(CFG + 0x7c, Width::B4, u64::from(HDR)).unwrap();
                bus.write(CFG + 0xc0, Width::B4, 0x11a0_f000).unwrap();
                regs.r[0] = CFG;
                regs.rets = 0x11a0_e004;
                regs.pc = ENTRY_BOOT_KERNEL;
                GuestRet::Continue
            })
            .func(0x11a0_f000, move |regs, bus| {
                let cfg = regs.r[0];
                let src = bus.read(cfg, Width::B4).unwrap() as u32;
                let dst = bus.read(cfg + 4, Width::B4).unwrap() as u32;
                let n = bus.read(cfg + 8, Width::B4).unwrap() as u32;
                for i in 0..n {
                    let b = bus.read(IMG + src - base + i, Width::B1).unwrap();
                    bus.write(dst + i, Width::B1, b).unwrap();
                }
                bus.write(cfg, Width::B4, u64::from(src + n)).unwrap();
                GuestRet::Rts
            })
            .func(0x11a0_e004, move |regs, _| {
                *got.borrow_mut() = Some(regs.r[0]);
                GuestRet::Halt
            });
        let mut core = RomCore::new(Box::new(cpu), RomModel::new());
        core.reset(0x11a0_e000);
        let (_, exit) = core.run(&mut bus, Budget::cycles(10_000));
        assert_eq!(exit, Exit::Halt(HaltReason::ScriptEnd), "{name}");
        assert_eq!(*seen.borrow(), Some(base + end), "{name}");
    }
}

/// `adi_rom_BootKernel` through a load hook in guest code, as the bootloader's `ram_boot`
/// uses it, with the reference boot emulator's model lines.
#[test]
fn boot_kernel_through_the_callers_load_hook() {
    const CFG: u32 = 0x0800_1000;
    const HDR: u32 = 0x0800_1300;
    const IMG: u32 = 0x8000_0000;
    let blocks = [
        blk(FIRST | IGNORE, 0x11a0_0000, 0x200, &[]),
        blk(0, 0x11a0_0000, 0, &pattern(0x100, 5)),
        fill_blk(0x1180_0000, 0x20, 0xdead_beef),
        blk(0, 0x0800_2000, 0, &pattern(8, 9)),
        blk(FINAL, 0x11a0_0000, 0, &[]),
    ];
    let image = blocks.concat();
    let stream_end = image.len() as u32;
    let (mut bus, trace) = bus_with(Vec::new(), 0x100, 0x10_0000);
    bus.load(IMG, &image).unwrap();
    let hook_calls = Rc::new(RefCell::new(0u32));
    let hc = hook_calls.clone();
    let cpu = GuestCpu::new(true)
        .func(0x11a0_e000, |regs, bus| {
            // ram_boot: zero the config, pHeader, pLoadFunction, CALL adi_rom_BootKernel(cfg)
            for i in (0..600).step_by(4) {
                bus.write(CFG + i, Width::B4, 0).unwrap();
            }
            bus.write(CFG + 0x7c, Width::B4, u64::from(HDR)).unwrap();
            bus.write(CFG + 0xc0, Width::B4, 0x11a0_f000).unwrap();
            regs.r[0] = CFG;
            regs.rets = 0x11a0_e004;
            regs.pc = ENTRY_BOOT_KERNEL;
            GuestRet::Continue
        })
        .func(0x11a0_f000, move |regs, bus| {
            // ram_boot_load_hook(cfg): copy dByteCount bytes from image + pSource to
            // pDestination, advance pSource.
            *hc.borrow_mut() += 1;
            let cfg = regs.r[0];
            let src = bus.read(cfg, Width::B4).unwrap() as u32;
            let dst = bus.read(cfg + 4, Width::B4).unwrap() as u32;
            let n = bus.read(cfg + 8, Width::B4).unwrap() as u32;
            for i in 0..n {
                let b = bus.read(IMG + src + i, Width::B1).unwrap();
                bus.write(dst + i, Width::B1, b).unwrap();
            }
            bus.write(cfg, Width::B4, u64::from(src + n)).unwrap();
            GuestRet::Rts
        })
        .func(0x11a0_e004, move |regs, bus| {
            // HRM 36-64: the address of the byte after the stream, in `pSource`'s terms.
            assert_eq!(regs.r[0], stream_end);
            let start = bus.read(RCU0_SVECT0, Width::B4).unwrap();
            assert_eq!(start, 0x11a0_0000);
            GuestRet::Halt
        });
    let mut core = RomCore::new(Box::new(cpu), RomModel::new());
    // the call observer sees each ROM call before the model serves it, with the caller's
    // registers (the board reads boot_step_begin's label this way)
    let calls = Rc::new(RefCell::new(Vec::new()));
    let cc = calls.clone();
    core.set_call_observer(Some(Box::new(move |pc, regs| {
        cc.borrow_mut().push((pc, regs.pc))
    })));
    core.reset(0x11a0_e000);
    let (_, exit) = core.run(&mut bus, Budget::cycles(10_000));
    assert_eq!(exit, Exit::Halt(HaltReason::ScriptEnd));
    assert!(
        !calls.borrow().is_empty(),
        "the observer saw the boot kernel's call"
    );
    assert!(
        calls
            .borrow()
            .iter()
            .all(|&(pc, at)| rom::in_rom(pc) && pc == at),
        "{:x?}",
        calls.borrow()
    );
    assert_eq!(*hook_calls.borrow(), 5 + 2, "five headers, two payloads");
    assert_eq!(mem(&bus, 0x11a0_0000, 0x100), pattern(0x100, 5));
    assert_eq!(mem(&bus, 0x0800_2000, 8), pattern(8, 9));
    assert_eq!(
        mem(&bus, 0x1180_0000, 8),
        [0xef, 0xbe, 0xad, 0xde, 0xef, 0xbe, 0xad, 0xde]
    );
    let c: Vec<u32> = blocks.iter().map(|b| code_of(b)).collect();
    assert_eq!(
        trace.lines(),
        [
            "bootkernel cfg 08001000".to_string(),
            format!("bootkernel block {:08x} 11a00000 0 200", c[0]),
            format!("bootkernel block {:08x} 11a00000 100 0", c[1]),
            format!("bootkernel block {:08x} 11800000 20 deadbeef", c[2]),
            format!("bootkernel block {:08x} 08002000 8 0", c[3]),
            format!("bootkernel block {:08x} 11a00000 0 0", c[4]),
            "bootkernel done, 5 blocks, start 11a00000".to_string(),
            "r 20000020/4=11a00000".to_string(),
        ]
    );
}

/// The SPI slave boot's command byte for a single-bit host staying single-bit (HRM 36-27,
/// Table 36-24, SPICMD); the master sends it before the stream (`boot_bfs_from_spi_flash`).
const SPICMD_SINGLE: u8 = 0x03;

/// The master's framing (observed): SPICMD 0x03 on its own, then each header, then
/// the payload in 1 KB pieces, FILL blocks as their header only.
fn master_pieces(blocks: &[Vec<u8>]) -> Vec<Vec<u8>> {
    let mut v = vec![vec![SPICMD_SINGLE]];
    for b in blocks {
        v.push(b[..16].to_vec());
        for c in b[16..].chunks(1024) {
            v.push(c.to_vec());
        }
    }
    v
}

fn slave_blocks() -> Vec<Vec<u8>> {
    vec![
        blk(FIRST | IGNORE, 0x11a0_0000, 0x100, &[]),
        blk(0, 0x0800_0000, 0, &pattern(3000, 11)),
        fill_blk(0x1180_0000, 0x40, 0x0102_0304),
        blk(IGNORE, 0x1180_1000, 0, &[0x55; 20]),
        blk(INIT, 0x11a0_0100, 0, &[]),
        blk(0, 0x1180_0040, 0, &pattern(1025, 2)),
        blk(FINAL, 0x11a0_0000, 0, &[]),
    ]
}

fn slave_boot(pieces: Vec<Vec<u8>>) -> (bus::SystemBus, Vec<bool>, usize) {
    let (mut bus, _t) = bus_with(Vec::new(), 0x200, 0x1000);
    let link = Rc::new(RefCell::new(QueueLink::new()));
    let mut m = RomModel::new().with_link(Box::new(link.clone()));
    let mut regs = Regs::reset(ENTRY_RESET);
    let mut pieces = pieces.into_iter();
    let mut waits = 0;
    loop {
        match m.service_regs(&mut regs, &mut bus) {
            Outcome::Wait => {
                waits += 1;
                assert_eq!(regs.pc, RESUME);
                let p = pieces
                    .next()
                    .expect("the kernel waits past the stream's end");
                link.borrow_mut().push(&p);
            }
            Outcome::Continue if regs.pc == 0x11a0_0100 => {
                assert!(!link.borrow().ready(), "busy while INIT runs");
                regs.pc = regs.rets; // the INIT function returns at once
            }
            Outcome::Continue => break,
            Outcome::Stop(s) => panic!("{s}"),
        }
    }
    assert_eq!(regs.pc, 0x11a0_0000);
    assert!(pieces.next().is_none());
    let hist = link.borrow().ready_history.clone();
    (bus, hist, waits)
}

#[test]
fn slave_boot_over_the_masters_1k_pieces() {
    let blocks = slave_blocks();
    let pieces = master_pieces(&blocks);
    let n = pieces.len();
    let (bus, hist, waits) = slave_boot(pieces);
    assert_eq!(waits, n);
    assert_eq!(hist, [true, false, true, false]);
    assert_eq!(mem(&bus, 0x0800_0000, 3000), pattern(3000, 11));
    assert_eq!(mem(&bus, 0x1180_0000, 4), [4, 3, 2, 1]);
    assert_eq!(mem(&bus, 0x1180_0040, 1025), pattern(1025, 2));
    assert_eq!(mem(&bus, 0x1180_1000, 4), [0; 4]);
    assert_eq!(bus.backing(RCU0_SVECT0, Width::B4), 0x11a0_0000);
}

#[test]
fn slave_boot_with_arbitrary_splits_including_mid_header() {
    let whole = [vec![SPICMD_SINGLE], slave_blocks().concat()].concat();
    let reference = slave_boot(master_pieces(&slave_blocks())).0;
    for size in [1usize, 7, 15, 17, 1000, 4096] {
        let pieces: Vec<Vec<u8>> = whole.chunks(size).map(|c| c.to_vec()).collect();
        let (bus, hist, _) = slave_boot(pieces);
        assert_eq!(hist, [true, false, true, false], "split {size}");
        for (a, n) in [(0x0800_0000u32, 3000usize), (0x1180_0000, 0x1100)] {
            assert_eq!(mem(&bus, a, n), mem(&reference, a, n), "split {size}");
        }
    }
}

/// HRM 36-27, Table 36-24: only a single-bit host that stays single-bit (0x03) is modelled;
/// the dual and quad switches (0x07, 0x0B) and a stream with no command byte (an LDR header's
/// first byte) stop the model, which names the byte.
#[test]
fn slave_stops_on_a_spicmd_other_than_single_bit() {
    let header_first = slave_blocks()[0][0];
    for code in [0x07u8, 0x0b, header_first] {
        let (mut bus, _t) = bus_with(Vec::new(), 0x200, 0x1000);
        let link = Rc::new(RefCell::new(QueueLink::new()));
        let mut m = RomModel::new().with_link(Box::new(link.clone()));
        let mut regs = Regs::reset(ENTRY_RESET);
        assert_eq!(m.service_regs(&mut regs, &mut bus), Outcome::Wait);
        assert!(link.borrow().ready(), "ready while waiting for SPICMD");
        link.borrow_mut()
            .push(&[vec![code], slave_blocks().concat()].concat());
        match m.service_regs(&mut regs, &mut bus) {
            Outcome::Stop(s) => assert_eq!(s.reason, StopReason::SpiCmd { code }),
            o => panic!("SPICMD {code:#04x}: {o:?}"),
        }
    }
}

#[test]
fn romcore_spins_while_the_slave_waits() {
    let (mut bus, _t) = bus_with(Vec::new(), 0x200, 0x1000);
    let link = Rc::new(RefCell::new(QueueLink::new()));
    let cpu = GuestCpu::new(true).func(0x11a0_0000, |_r, _b| GuestRet::Halt);
    let mut core = RomCore::new(
        Box::new(cpu),
        RomModel::new().with_link(Box::new(link.clone())),
    );
    core.reset(ENTRY_RESET);
    assert_eq!(core.run(&mut bus, Budget::cycles(500)), (500, Exit::Budget));
    assert_eq!(core.cycles(), 500);
    assert_eq!(core.regs().pc, RESUME);
    assert_eq!(
        core.run(&mut bus, Budget::instructions(3)),
        (1, Exit::Budget)
    );
    link.borrow_mut()
        .push(&[vec![SPICMD_SINGLE], blk(FINAL | FIRST, 0x11a0_0000, 0, &[])].concat());
    assert_eq!(
        core.run(&mut bus, Budget::cycles(500)),
        (1, Exit::Halt(HaltReason::ScriptEnd))
    );
}

#[test]
fn a_model_stop_is_a_breakpoint_with_a_reason() {
    let (mut bus, _t) = bus_with(Vec::new(), 0x100, 0x1000);
    let cpu = GuestCpu::new(true).func(0x11a0_0000, |regs, _b| {
        regs.rets = 0x11a0_0004;
        regs.pc = 0x0400_1234; // a ROM address that is no routine's entry
        GuestRet::Continue
    });
    let mut core = RomCore::new(Box::new(cpu), RomModel::new());
    core.reset(0x11a0_0000);
    assert_eq!(
        core.run(&mut bus, Budget::cycles(100)),
        (1, Exit::Breakpoint(0x0400_1234))
    );
    assert_eq!(core.stop().unwrap().reason, StopReason::UnknownEntry);
}

/// A snapshot taken while the kernel is suspended in an INIT call restores into a fresh model
/// that finishes the boot identically.
#[test]
fn snapshot_while_suspended_in_init_resumes_identically() {
    let stream = [
        blk(FIRST | IGNORE, 0x11a0_0000, 0, &[]),
        blk(0, 0x1180_0000, 0, &pattern(64, 1)),
        blk(INIT, 0x11a0_0100, 0, &[]),
        blk(0, 0x1180_0100, 0, &pattern(64, 2)),
        fill_blk(0x1180_0200, 16, 7),
        blk(FINAL, 0x11a0_0000, 0, &[]),
    ]
    .concat();
    let run_to_init = || {
        let (mut bus, trace) = bus_with(stream.clone(), 0x100, 0x1000);
        let mut regs = Regs::reset(ENTRY_RESET);
        let mut m = RomModel::new();
        assert_eq!(m.service_regs(&mut regs, &mut bus), Outcome::Continue);
        assert_eq!(regs.pc, 0x11a0_0100);
        assert!(m.kernel().unwrap().in_guest_call());
        (bus, trace, regs, m)
    };
    let (mut bus_a, trace_a, mut regs_a, mut m_a) = run_to_init();
    let mut snap = Vec::new();
    m_a.snapshot(&mut snap).unwrap();
    let mut bus_snap = Vec::new();
    bus_a.snapshot(&mut bus_snap).unwrap();
    // A fresh model and bus, restored.
    let (mut bus_b, trace_b, _, _) = run_to_init();
    bus_b.restore(&mut bus_snap.as_slice()).unwrap();
    let mut m_b = RomModel::new();
    m_b.restore(&mut snap.as_slice()).unwrap();
    let mut snap2 = Vec::new();
    m_b.snapshot(&mut snap2).unwrap();
    assert_eq!(snap, snap2, "restore is the identity on the next snapshot");
    let mut regs_b = regs_a.clone();
    let n_a = trace_a.lines().len();
    let n_b = trace_b.lines().len();
    for (m, regs, bus) in [
        (&mut m_a, &mut regs_a, &mut bus_a),
        (&mut m_b, &mut regs_b, &mut bus_b),
    ] {
        regs.pc = regs.rets;
        assert_eq!(m.service_regs(regs, bus), Outcome::Continue);
        assert_eq!(regs.pc, 0x11a0_0000);
    }
    assert_eq!(regs_a, regs_b);
    assert_eq!(trace_a.lines()[n_a..], trace_b.lines()[n_b..]);
    let (mut sa, mut sb) = (Vec::new(), Vec::new());
    bus_a.snapshot(&mut sa).unwrap();
    bus_b.snapshot(&mut sb).unwrap();
    assert!(sa == sb, "bus state after the boot differs");
    assert_eq!(mem(&bus_a, 0x1180_0100, 64), pattern(64, 2));
}

#[test]
fn romcore_snapshot_round_trip() {
    let (mut bus, _t) = bus_with(Vec::new(), 0x200, 0x1000);
    let link = Rc::new(RefCell::new(QueueLink::new()));
    let mk = |link: Rc<RefCell<QueueLink>>| {
        RomCore::new(
            Box::new(GuestCpu::new(true)),
            RomModel::new().with_link(Box::new(link)),
        )
    };
    let mut a = mk(link.clone());
    a.reset(ENTRY_RESET);
    link.borrow_mut().push(&[SPICMD_SINGLE]);
    link.borrow_mut().push(&slave_blocks().concat()[..40]);
    let _ = a.run(&mut bus, Budget::cycles(10));
    assert!(a.model().kernel_active());
    let mut s = Vec::new();
    a.snapshot(&mut s).unwrap();
    let mut b = mk(link);
    b.restore(&mut s.as_slice()).unwrap();
    let mut s2 = Vec::new();
    b.snapshot(&mut s2).unwrap();
    assert_eq!(s, s2);
    assert_eq!(a.regs(), b.regs());
}

/// The model works on a `NullCpu`'s registers: set them, call `service`, check registers and
/// memory.
#[test]
fn service_on_a_null_cpu() {
    let (mut bus, _t) = bus_with(
        [
            blk(0, 0x1180_0000, 0, &[5, 6, 7, 8]),
            blk(FINAL, 0x11a0_0000, 0, &[]),
        ]
        .concat(),
        0x100,
        0x1000,
    );
    let mut null = NullCpu::new(vec![]);
    null.reset(0x11a0_0000);
    let mut m = RomModel::new();
    // u32_divmod(100, 7) returns (14, 2) and goes back to RETS.
    let r = null.regs_mut();
    r.r[0] = 100;
    r.r[1] = 7;
    r.rets = 0x11a0_0010;
    r.pc = 0x0402_0b84;
    assert_eq!(m.service(&mut null, &mut bus), Outcome::Continue);
    assert_eq!(
        (null.regs().r[0], null.regs().r[1], null.regs().pc),
        (14, 2, 0x11a0_0010)
    );
    // The reset path.
    null.regs_mut().pc = ENTRY_RESET;
    assert_eq!(m.service(&mut null, &mut bus), Outcome::Continue);
    assert_eq!(null.regs().pc, 0x11a0_0000);
    assert_eq!(mem(&bus, 0x1180_0000, 4), [5, 6, 7, 8]);
}

/// Wrapping a core that never enters the ROM changes nothing it does (a `NullCpu` script,
/// single-stepped because it has no trap).
#[test]
fn romcore_is_transparent_outside_the_rom() {
    let script = vec![
        NOp::Write {
            addr: 0x1180_0000,
            width: Width::B4,
            value: 0x1234_5678,
        },
        NOp::Read {
            addr: 0x1180_0000,
            width: Width::B2,
        },
        NOp::Delay(5),
        NOp::Read {
            addr: 0x2000_0004,
            width: Width::B4,
        },
        NOp::Halt,
    ];
    let run = |wrap: bool| {
        let (mut bus, trace) = bus_with(Vec::new(), 0x100, 0x1000);
        let mut null = NullCpu::new(script.clone());
        null.reset(0x11a0_0000);
        let mut cpu: Box<dyn Cpu> = if wrap {
            Box::new(RomCore::new(Box::new(null), RomModel::new()))
        } else {
            Box::new(null)
        };
        let r = cpu.run(&mut bus, Budget::cycles(1000));
        let obs = if wrap {
            let rc = cpu.as_any().downcast_ref::<RomCore>().unwrap();
            assert!(!rc.has_traps());
            rc.inner()
                .as_any()
                .downcast_ref::<NullCpu>()
                .unwrap()
                .observed()
                .to_vec()
        } else {
            cpu.as_any()
                .downcast_ref::<NullCpu>()
                .unwrap()
                .observed()
                .to_vec()
        };
        (r, obs, trace.lines(), cpu.cycles())
    };
    assert_eq!(run(true), run(false));
}
