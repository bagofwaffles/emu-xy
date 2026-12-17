//! The real boot chain on the interpreter: the functional ROM (`rom::RomCore`) boots the master
//! from the SPI flash image through `devices::bootloader::install`'s device models inside
//! `bus::Machine`. The ROM model loads spiboot from the flash; spiboot executes on the
//! interpreter and asks the ROM to boot the bootloader slot, whose stream contains the INIT
//! block the kernel calls as guest code before the FINAL block hands over to the bootloader.
//!
//! Needs `$OPXY_IMAGES/opxy_flash.bin` (`CONTRIBUTING.md`); reports itself SKIPPED otherwise.
//! Nothing from the image is embedded here: the test counts the kernel's own `bootkernel done`
//! lines (two: spiboot's stream and the bootloader's) and checks the core's exit.

use std::cell::RefCell;
use std::path::PathBuf;
use std::rc::Rc;

use bus::{CoreId, Machine, MemoryMap, Progress, SystemBus};
use cpu_api::{Cpu, Hooks, MmrEvent};
use cpu_bf::interp::Interp;
use devices::bootloader::{install, Config};
use rom::{Rom, RomCore, RomModel, ENTRY_RESET};

fn images_dir() -> Option<PathBuf> {
    let d = PathBuf::from(std::env::var_os("OPXY_IMAGES")?);
    d.join("opxy_flash.bin").is_file().then_some(d)
}

#[test]
fn rom_model_boots_spiboot_and_the_bootloader_init_stage_on_the_interpreter() {
    let Some(images) = images_dir() else {
        eprintln!("SKIPPED: needs OPXY_IMAGES with opxy_flash.bin");
        return;
    };
    let flash = std::fs::read(images.join("opxy_flash.bin")).unwrap();
    let mut bus = SystemBus::new(CoreId(0), MemoryMap::bf703());
    let cfg = Config {
        flash,
        ..Config::new()
    };
    install(&mut bus, cfg).expect("bootloader devices");
    let rom = Rom::select(Some(&images), RomModel::new()).expect("rom back end");
    assert!(rom.is_model(), "no ROM dump: the functional model runs");

    let lines: Rc<RefCell<Vec<String>>> = Rc::new(RefCell::new(Vec::new()));
    let l = lines.clone();
    bus.set_mmr_hook(Some(Box::new(move |ev: &MmrEvent<'_>| {
        if let MmrEvent::Line(s) = ev {
            l.borrow_mut().push((*s).to_string());
        } else if std::env::var_os("WP11_BOOT_TRACE").is_some() {
            l.borrow_mut().push(format!("{ev:?}"));
        }
    })));
    let mut cpu = Interp::new();
    let entries: Rc<RefCell<Vec<u32>>> = Rc::new(RefCell::new(Vec::new()));
    let e = entries.clone();
    let hist: Rc<RefCell<std::collections::BTreeMap<u32, u64>>> = Rc::default();
    let h = hist.clone();
    let want_hist = std::env::var_os("WP11_BOOT_HIST").is_some();
    cpu.set_hooks(Hooks {
        func_entry: Some(Box::new(move |pc| e.borrow_mut().push(pc))),
        insn: want_hist.then(|| -> cpu_api::PcHook {
            Box::new(move |pc| *h.borrow_mut().entry(pc).or_insert(0) += 1)
        }),
        ..Hooks::none()
    });
    let mut core = rom.attach(Box::new(cpu), &mut bus).expect("attach");
    core.reset(ENTRY_RESET);

    let mut m = Machine::new(10_000);
    let id = m.add_core(core, bus, 400_000_000);
    m.reset_devices();
    let limit_ns: u64 = std::env::var("WP11_BOOT_NS")
        .ok()
        .and_then(|v| v.parse().ok())
        .unwrap_or(400_000_000);
    let mut now = 0u64;
    let mut progress = Progress::Ran;
    while now < limit_ns {
        now += 1_000_000;
        progress = m.run_until(now);
        let done = lines
            .borrow()
            .iter()
            .filter(|s| s.starts_with("bootkernel done"))
            .count();
        if done >= 2 || matches!(progress, Progress::Stuck) {
            break;
        }
    }
    let rc = m
        .cpu(id)
        .as_any()
        .downcast_ref::<RomCore>()
        .expect("the ROM core");
    assert!(rc.stop().is_none(), "ROM model stop: {:?}", rc.stop());
    let done: Vec<String> = lines
        .borrow()
        .iter()
        .filter(|s| s.starts_with("bootkernel done"))
        .cloned()
        .collect();
    if done.len() < 2 {
        let all = lines.borrow();
        let tail: Vec<&String> = all.iter().rev().take(40).collect();
        let r = rc.inner().regs();
        let inner = rc.inner().as_any().downcast_ref::<Interp>().unwrap();
        let mem = m.bus(id).memory(r.retx, 16).unwrap_or(&[]);
        let at = cpu_bf::decode::decode(mem).map(|i| cpu_bf::decode::format_insn(&i, r.retx));
        eprintln!(
            "last exception {:?}; at RETX: {at:?}",
            inner.last_exception()
        );
        eprintln!(
            "loop registers: lc {:x?} lt {:x?} lb {:x?} rets {:#x}",
            r.lc, r.lt, r.lb, r.rets
        );
        if want_hist {
            let hh = hist.borrow();
            let hot: Vec<(&u32, &u64)> = hh.iter().filter(|(_, c)| **c >= 1000).collect();
            eprintln!("hot pcs (>= 1000 executions), by address: {hot:x?}");
        }
        if let Some(path) = std::env::var_os("WP11_BOOT_DUMP") {
            let l1 = m.bus(id).memory(0x11a0_0000, 0x1_0000).unwrap_or(&[]);
            std::fs::write(path, l1).ok();
        }
        panic!(
            "expected spiboot's and the bootloader's `bootkernel done` lines after {now} ns, got {done:?} ({progress:?}, state {:?}, pc {:#x} seqstat {:#x} retx {:#x} ipend {:#x} ilat {:#x} imask {:#x} sp {:#x}); last lines (newest first): {tail:#?}",
            m.core_state(id), r.pc, r.seqstat, r.retx, r.ipend, r.ilat, r.imask, r.sp
        );
    }
    let regs = rc.inner().regs();
    eprintln!(
        "boot chain: {} kernel lines, {} call entries, pc {:#x}, ipend {:#x}, {progress:?} at {now} ns",
        done.len(),
        entries.borrow().len(),
        regs.pc,
        regs.ipend
    );
    assert!(
        !entries.borrow().is_empty(),
        "spiboot and the INIT block made calls on the interpreter"
    );
}
