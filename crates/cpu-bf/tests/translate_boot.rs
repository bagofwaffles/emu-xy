//! The real boot chain on both tiers: the functional ROM boots spiboot and the
//! bootloader's INIT stage from `$OPXY_IMAGES/opxy_flash.bin` inside `bus::Machine`, as
//! `tests/interp_boot.rs` does, once on the interpreter and once on the translator. Every MMR
//! event (the bus hook's reads, writes and model lines, and the core's own CEC/CPLB accesses and
//! `interrupt`/`rti`/`idle` lines, in order) is collected from both runs and must be identical
//! byte for byte, as must the final register file. Reports itself SKIPPED without the image.

use std::cell::RefCell;
use std::path::PathBuf;
use std::rc::Rc;
use std::time::Instant;

use bus::{CoreId, Machine, MemoryMap, Progress, SystemBus};
use cpu_api::{Cpu, Hooks, MmrEvent, Regs};
use cpu_bf::interp::Interp;
use cpu_bf::translate::Translator;
use devices::bootloader::{install, Config};
use rom::{Rom, RomCore, RomModel, ENTRY_RESET};

fn images_dir() -> Option<PathBuf> {
    let d = PathBuf::from(std::env::var_os("OPXY_IMAGES")?);
    d.join("opxy_flash.bin").is_file().then_some(d)
}

pub struct BootRun {
    pub lines: Vec<String>,
    pub regs: Regs,
    pub instructions: u64,
    pub seconds: f64,
    pub kernel_done: usize,
    pub stats: Option<cpu_bf::translate::Stats>,
}

/// Boot with `cpu` until the kernel has reported both streams done (or the guest-time limit).
pub fn boot(images: &std::path::Path, cpu: Box<dyn Cpu>, translator: bool) -> BootRun {
    let flash = std::fs::read(images.join("opxy_flash.bin")).unwrap();
    let mut bus = SystemBus::new(CoreId(0), MemoryMap::bf703());
    let cfg = Config {
        flash,
        ..Config::new()
    };
    install(&mut bus, cfg).expect("bootloader devices");
    let rom = Rom::select(Some(images), RomModel::new()).expect("rom back end");
    assert!(rom.is_model(), "no ROM dump: the functional model runs");
    let lines: Rc<RefCell<Vec<String>>> = Rc::new(RefCell::new(Vec::new()));
    let l = lines.clone();
    bus.set_mmr_hook(Some(Box::new(move |ev: &MmrEvent<'_>| {
        l.borrow_mut().push(format!("{ev:?}"));
    })));
    let mut cpu = cpu;
    let l = lines.clone();
    cpu.set_hooks(Hooks {
        mmr: Some(Box::new(move |ev: &MmrEvent<'_>| {
            l.borrow_mut().push(format!("core {ev:?}"));
        })),
        ..Hooks::none()
    });
    let mut core = rom.attach(cpu, &mut bus).expect("attach");
    core.reset(ENTRY_RESET);
    let mut m = Machine::new(10_000);
    let id = m.add_core(core, bus, 400_000_000);
    m.reset_devices();
    let limit_ns: u64 = std::env::var("WP12_BOOT_NS")
        .ok()
        .and_then(|v| v.parse().ok())
        .unwrap_or(400_000_000);
    let t = Instant::now();
    let mut now = 0u64;
    let mut progress = Progress::Ran;
    while now < limit_ns {
        now += 1_000_000;
        progress = m.run_until(now);
        let done = lines
            .borrow()
            .iter()
            .filter(|s| s.contains("bootkernel done"))
            .count();
        if done >= 2 || matches!(progress, Progress::Stuck) {
            break;
        }
    }
    let seconds = t.elapsed().as_secs_f64();
    let rc = m
        .cpu(id)
        .as_any()
        .downcast_ref::<RomCore>()
        .expect("the ROM core");
    assert!(rc.stop().is_none(), "ROM model stop: {:?}", rc.stop());
    let (instructions, stats) = if translator {
        let t = rc.inner().as_any().downcast_ref::<Translator>().unwrap();
        (t.instructions(), Some(t.stats))
    } else {
        let i = rc.inner().as_any().downcast_ref::<Interp>().unwrap();
        (i.instructions(), None)
    };
    let kernel_done = lines
        .borrow()
        .iter()
        .filter(|s| s.contains("bootkernel done"))
        .count();
    let regs = rc.inner().regs().clone();
    eprintln!(
        "{}: {} kernel lines, {instructions} instructions in {seconds:.2} s ({:.1} M/s), {} MMR events, {progress:?} at {now} ns, pc {:#x}",
        if translator { "translator" } else { "interpreter" },
        kernel_done,
        instructions as f64 / seconds / 1e6,
        lines.borrow().len(),
        regs.pc
    );
    BootRun {
        lines: lines.take(),
        regs,
        instructions,
        seconds,
        kernel_done,
        stats,
    }
}

#[test]
fn boot_chain_mmr_trace_is_identical_on_both_tiers() {
    let Some(images) = images_dir() else {
        eprintln!("SKIPPED: needs OPXY_IMAGES with opxy_flash.bin");
        return;
    };
    let a = boot(&images, Box::new(Interp::new()), false);
    let b = boot(&images, Box::new(Translator::new()), true);
    assert_eq!(a.kernel_done, 2, "the interpreter boots both streams");
    assert_eq!(b.kernel_done, 2, "the translator boots both streams");
    if a.lines != b.lines {
        let first = a
            .lines
            .iter()
            .zip(b.lines.iter())
            .position(|(x, y)| x != y)
            .unwrap_or(a.lines.len().min(b.lines.len()));
        let ctx = |v: &Vec<String>| -> Vec<String> {
            v[first.saturating_sub(3)..(first + 3).min(v.len())].to_vec()
        };
        panic!(
            "MMR traces differ at event {first} of {} / {}:\n interpreter: {:#?}\n translator: {:#?}",
            a.lines.len(),
            b.lines.len(),
            ctx(&a.lines),
            ctx(&b.lines)
        );
    }
    assert_eq!(a.regs, b.regs, "final registers");
    assert_eq!(a.instructions, b.instructions, "instructions executed");
    eprintln!("translator stats: {:?}", b.stats.unwrap());
}
