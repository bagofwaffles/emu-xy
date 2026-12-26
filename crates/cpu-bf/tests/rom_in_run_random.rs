//! ROM services in the run (`Translator::serve_trap`, `pin::p_rom`, `docs/rom.md`, "Services
//! without an exit") against services that end it: the core as the board has it (`rom::RomCore`
//! around the translator), with its trap service and without, given the same runs over random
//! programs that call the boot ROM's routines. After every run the count, the exit, the registers,
//! the bus's log with its times and what the call observer saw are the same, and at the end the
//! memory and the snapshot. The runs differ in length and overrun, begin turns of their own, meet
//! interrupts (one raised by a routine's own store too), accesses that end the run or its turns, a
//! debugger's trap at a routine and single steps. Half the programs have no observer, and some
//! get one on the way: without it pinned code calls the routines that only compute by itself
//! (`Cpu::set_pure_services`).
mod harness;

use cpu_api::{Budget, Bus, BusFault, Cpu, Exit, IrqLines, Ivg, RamWindow, Regs};
use cpu_api::{TrapSlot, Traps, Turns, Width};
use cpu_bf::timing::TimingConfig;
use cpu_bf::translate::Translator;
use harness::*;
use rom::{RomCore, RomModel};
use std::cell::RefCell;
use std::rc::Rc;

const HANDLER: u32 = CODE_BASE + 0x4000;
/// `RTS`: where a sparse switch goes that does not go to a routine.
const RETURN: u32 = CODE_BASE + 0x4100;
const TABLE: u32 = DATA_BASE + 0x400;
const PLAIN: u32 = 0x2004_5000;
/// A store here raises the interrupt at once; one there asks for the run's end.
const RAISE: u32 = 0x2004_6000;
const YIELD: u32 = 0x2004_6010;

const F32_ADD: u32 = 0x0402_18e2;
const MEMCPY: u32 = 0x0402_01c4;
const SWITCH: u32 = 0x0402_2a84;
/// Routines of registers alone: sums, conversions, comparisons, divisions of 32 and 64 bits.
const PURE: [u32; 8] = [
    F32_ADD,
    0x0402_1ac0,
    0x0402_0fd8,
    0x0402_1854,
    0x0402_17fc,
    0x0402_0b84,
    0x0402_279c,
    0x0402_0b22,
];

/// [`RamBus`] with the two registers.
struct World {
    ram: RamBus,
    yielding: bool,
}

impl Bus for World {
    fn read(&mut self, addr: u32, w: Width) -> Result<u64, BusFault> {
        self.ram.read(addr, w)
    }
    fn write(&mut self, addr: u32, w: Width, v: u64) -> Result<(), BusFault> {
        self.ram.write(addr, w, v)?;
        if addr & !3 == RAISE {
            self.ram.set_irq(11, true);
            self.ram.set_irq(11, false);
        }
        self.yielding |= addr & !3 == YIELD;
        Ok(())
    }
    fn fetch(&mut self, addr: u32, w: Width) -> Result<u64, BusFault> {
        self.ram.fetch(addr, w)
    }
    fn ram_windows(&mut self, sink: &mut dyn FnMut(RamWindow)) {
        self.ram.ram_windows(sink);
    }
    fn elapse(&mut self, cycles: u64) {
        self.ram.elapse(cycles);
    }
    fn turns_over(&mut self) -> bool {
        self.yielding || self.ram.turns_over()
    }
    fn yield_requested(&mut self) -> bool {
        self.yielding
    }
    fn poll_irq(&mut self) -> Option<IrqLines> {
        self.ram.poll_irq()
    }
}

/// SplitMix64 (Steele, Lea and Flood, 2014).
struct Rng(u64);

impl Rng {
    fn below(&mut self, n: u64) -> u64 {
        self.0 = self.0.wrapping_add(0x9e37_79b9_7f4a_7c15);
        let mut z = self.0;
        z = (z ^ (z >> 30)).wrapping_mul(0xbf58_476d_1ce4_e5b9);
        z = (z ^ (z >> 27)).wrapping_mul(0x94d0_49bb_1331_11eb);
        (z ^ (z >> 31)) % n
    }
}

/// `CALL.A to`.
fn call(to: u32) -> [u16; 4] {
    [0xde00, (to >> 16) as u16, to as u16, 0]
}

/// `Rr = [Pp + 4 * k]`, or the store.
fn mem(store: bool, r: u64, p: u16, k: u64) -> u16 {
    0xa000 | u16::from(store) << 12 | (k as u16) << 6 | p << 3 | r as u16
}

/// `Rr = v (X)`, 7 bits.
fn imm(r: u16, v: u16) -> u16 {
    0x6000 | v << 3 | r
}

/// Blocks in a ring: P0 the switch's table, P1 L1 data, P2 L2, P3 registers, P4 [`RAISE`], P5 a
/// loop count. R6 takes CYCLES, R7 is the handler's.
fn program(r: &mut Rng) -> Vec<u16> {
    let mut code = Vec::new();
    for _ in 0..5 + r.below(12) {
        for _ in 0..r.below(7) {
            code.push(match r.below(12) {
                0 | 1 => mem(false, r.below(6), 1, r.below(16)),
                2 => mem(true, r.below(6), 1, r.below(16)),
                3 => mem(false, r.below(6), 2, r.below(16)),
                4 => mem(true, r.below(6), 2, r.below(16)),
                5 => mem(r.below(2) != 0, r.below(6), 3, r.below(8)),
                6 => 0x31b6,
                7 => mem(true, 0, 4, [0, 0, 0, 4][r.below(4) as usize]),
                // R += imm7
                _ => 0x6400 | (r.below(128) as u16) << 3 | r.below(6) as u16,
            });
        }
        match r.below(10) {
            0..=4 => code.extend(call(PURE[r.below(8) as usize])),
            5 => {
                // R0 = P2; R1 = P1; R2 = 12
                code.extend([0x3042, 0x3049, imm(2, 12)]);
                code.extend(call(MEMCPY));
            }
            6 => {
                // To registers: R0 = P3 or P4 (and sometimes R0 += 16); R1 = P1; R2 = 4
                code.push(0x3043 + r.below(2) as u16);
                if r.below(3) == 0 {
                    code.push(0x6400 | 16 << 3);
                }
                code.extend([0x3049, imm(2, 4)]);
                code.extend(call(MEMCPY));
            }
            7 => {
                code.push(imm(0, r.below(3) as u16));
                code.extend(call(SWITCH));
            }
            8 => {
                // LSETUP (top, bottom) LC0 = P5; top: R3 = R3 + R1; bottom: CALL
                code.extend([0xe0a2, 0x5003, 0x50cb]);
                code.extend(call(PURE[r.below(8) as usize]));
            }
            _ => {
                // CC = BITTST(Rr, bit); IF CC JUMP over the call
                code.push(0x4900 | (r.below(6) as u16) << 3 | r.below(6) as u16);
                code.push(0x1800 | 5);
                code.extend(call(PURE[r.below(8) as usize]));
            }
        }
    }
    // JUMP.S to the start
    let back = -(code.len() as i32);
    code.push(0x2000 | (back as u16 & 0xfff));
    code
}

/// What the observer saw: the routine, R0, R1, CYCLES, ILAT and RETS.
type Log = Rc<RefCell<Vec<(u32, u32, u32, u64, u32, u32)>>>;

struct Side {
    core: RomCore,
    bus: World,
    calls: Log,
}

#[derive(Clone, Copy, Debug)]
struct Kind {
    timed: bool,
    pinned: bool,
    /// Cacheable L2: priced accesses.
    cached: bool,
    /// The run the observer comes before.
    observed: usize,
}

fn side(code: &[u16], kind: Kind, tier_after: u32, served: bool, seed: u64) -> Side {
    let mut ram = RamBus::new();
    ram.windows = true;
    let bytes = |code: &[u16]| -> Vec<u8> { code.iter().flat_map(|p| p.to_le_bytes()).collect() };
    ram.write_mem(CODE_BASE, &bytes(code));
    // R7 += 1; RTI
    ram.write_mem(HANDLER, &bytes(&[0x640f, 0x0011]));
    ram.write_mem(RETURN, &bytes(&[0x0010]));
    // Two keys: 1 goes on to a routine, 2 and the default return.
    for (k, v) in [2, 1, 2, RETURN, F32_ADD, RETURN].iter().enumerate() {
        ram.write_mem(TABLE + 4 * k as u32, &u32::to_le_bytes(*v));
    }
    let mut t = Translator::new();
    t.set_tier_after(tier_after);
    t.set_pinned(kind.pinned);
    if kind.timed {
        let mut c = TimingConfig::new();
        c.block_mode = true;
        t.keep_timing_model(c);
    }
    t.reset(CODE_BASE);
    t.interp_mut().cec_mut().evt[11] = HANDLER;
    if kind.cached {
        // Everything granted, and all but the core's own cacheable (L1DM_DCPLB_DFLT, L1DM_DCTL).
        let m = t.interp_mut().mmu_mut();
        m.write(0x1fc0_0010, 0xff1);
        m.write(0x1fc0_0004, 2);
    }
    let mut r = Rng(seed);
    let g = t.regs_mut();
    g.ipend = 1 << 15;
    g.imask |= 1 << 11;
    g.syscfg |= 2;
    g.p = [TABLE, DATA_BASE, L2_BASE, PLAIN, RAISE, 3];
    g.r = std::array::from_fn(|_| r.below(1 << 32) as u32);
    g.r[7] = 0;
    let mut core = RomCore::new(Box::new(t), RomModel::new());
    if !served {
        // The owner's loop serves them all, as before there was a trap service.
        core.inner_mut().set_trap_service(None);
    }
    Side {
        core,
        bus: World {
            ram,
            yielding: false,
        },
        calls: Log::default(),
    }
}

fn observe(s: &mut Side) {
    let l = s.calls.clone();
    s.core.set_call_observer(Some(Box::new(move |pc, r: &Regs| {
        let seen = (pc, r.r[0], r.r[1], r.cycles64(), r.ilat, r.rets);
        l.borrow_mut().push(seen);
    })));
}

fn inner(s: &Side) -> &Translator {
    s.core.inner().as_any().downcast_ref().expect("translator")
}

#[derive(Clone, Copy, Debug)]
enum Do {
    Run(Budget),
    /// A run of several turns, and how many MMR accesses on they are over.
    Turns(Budget, u64, usize),
    /// One instruction, as the machine steps: the turn's budget, every other address trapped.
    Step(Budget),
}

fn act(s: &mut Side, what: Do) -> (u64, Exit, Turns) {
    s.bus.yielding = false;
    let mut t = Turns::default();
    let (n, exit) = match what {
        Do::Run(b) => s.core.run(&mut s.bus, b),
        Do::Turns(b, step, until) => {
            t = Turns {
                step,
                step_ns: 50,
                left: 40,
                end: b.cycles,
                start_ns: 1000,
                ..t
            };
            s.bus.ram.turns_until = s.bus.ram.log.len() + until;
            s.core.run_turns(&mut s.bus, b, &mut t)
        }
        Do::Step(b) => {
            let pc = s.core.regs().pc;
            let traps = Traps {
                ranges: vec![(0, pc), (pc + 1, u32::MAX)],
                addrs: Vec::new(),
            };
            assert!(s.core.set_traps(TrapSlot::Step, traps));
            let r = s.core.run(&mut s.bus, b);
            s.core.set_traps(TrapSlot::Step, Traps::EMPTY);
            r
        }
    };
    (n, exit, t)
}

/// What a program's runs met.
#[derive(Default, Debug)]
struct Met {
    calls: u64,
    inline: u64,
    pure: u64,
    interrupts: u64,
    breakpoints: u64,
    begun: u64,
    yields: u64,
}

fn compare(seed: u64, kind: Kind, met: &mut Met) {
    let mut r = Rng(seed);
    let code = program(&mut r);
    let tier = 1 + r.below(3) as u32;
    let [mut a, mut b] = [true, false].map(|on| side(&code, kind, tier, on, seed));
    let long = r.below(3) == 0;
    let mut trap = false;
    for k in 0..400 {
        let what = format!("seed {seed} {kind:?} step {k}");
        if k == kind.observed {
            observe(&mut a);
            observe(&mut b);
        }
        if r.below(12) == 0 {
            a.core.raise(Ivg::SEC);
            b.core.raise(Ivg::SEC);
        }
        if r.below(if trap { 6 } else { 60 }) == 0 {
            trap = !trap;
            let at = PURE[r.below(8) as usize];
            let addrs = [at, MEMCPY, SWITCH];
            for s in [&mut a, &mut b] {
                let t = if trap {
                    Traps::addrs(addrs)
                } else {
                    Traps::EMPTY
                };
                assert!(s.core.set_traps(TrapSlot::Debug, t));
            }
        }
        let most = [8, 30, 200, if long { 40_000 } else { 900 }][r.below(4) as usize];
        let cycles = 1 + r.below(most);
        let overrun = [0, 5, 20, 100][r.below(4) as usize];
        let budget = Budget::cycles(cycles).with_overrun(overrun);
        let act_on = match r.below(20) {
            0 => Do::Step(budget),
            1 => Do::Run(Budget::instructions(1 + r.below(40))),
            2..=9 => {
                let step = 1 + r.below(60);
                let until = [1, 2, 5, usize::MAX / 2][r.below(4) as usize];
                Do::Turns(budget, step, until)
            }
            _ => Do::Run(budget),
        };
        let (x, y) = (act(&mut a, act_on), act(&mut b, act_on));
        assert_eq!(x, y, "{what}: {act_on:?}: count, exit and turns");
        assert_eq!(*a.calls.borrow(), *b.calls.borrow(), "{what}: the calls");
        assert_eq!(
            a.core.regs(),
            b.core.regs(),
            "{what}: {act_on:?}: registers"
        );
        let logs = [&a, &b].map(|s| (&s.bus.ram.log, &s.bus.ram.elapsed_at, s.bus.ram.elapsed));
        assert_eq!(logs[0], logs[1], "{what}: {act_on:?}: accesses");
        assert_eq!(a.bus.yielding, b.bus.yielding);
        assert_eq!(a.core.instructions(), b.core.instructions(), "{what}");
        met.breakpoints += u64::from(matches!(x.1, Exit::Breakpoint(_)));
        met.begun += x.2.begun;
        met.yields += u64::from(a.bus.yielding);
    }
    let (ra, rb) = (&a.bus.ram, &b.bus.ram);
    assert!(ra.data == rb.data && ra.l2 == rb.l2, "seed {seed}: memory");
    let snap = |s: &Side| {
        let mut v = Vec::new();
        s.core.snapshot(&mut v).unwrap();
        v
    };
    assert!(snap(&a) == snap(&b), "seed {seed} {kind:?}: the snapshots");
    met.calls += a.calls.borrow().len() as u64;
    met.inline += inner(&a).stats.rom_inline;
    let pure = inner(&a).stats.rom_pure;
    assert!(pure == 0 || kind.observed > 0, "calls no observer saw");
    met.pure += pure;
    assert_eq!(inner(&b).stats.rom_inline, 0);
    met.interrupts += u64::from(a.core.regs().r[7]);
}

#[test]
fn services_in_the_run_leave_what_services_that_end_it_leave() {
    let seeds: u64 = std::env::var("EMU_XY_SEEDS").map_or(40, |v| v.parse().unwrap());
    for (timed, pinned) in [(true, true), (true, false), (false, true), (false, false)] {
        let mut met = Met::default();
        for seed in 0..seeds {
            let kind = Kind {
                timed,
                pinned,
                cached: seed % 2 == 0,
                observed: [0, 100, usize::MAX, usize::MAX][seed as usize % 4],
            };
            compare(seed, kind, &mut met);
        }
        eprintln!("timed {timed} pinned {pinned}: {met:?}");
        let exact = cfg!(any(feature = "timing-data", feature = "timing-fetch"));
        if timed && exact {
            // Priced services are the owner's.
            assert_eq!(met.inline, 0);
        } else {
            assert!(met.inline > met.calls / 2, "{met:?}");
            let has = cfg!(all(target_os = "macos", target_arch = "aarch64")) && pinned;
            assert_eq!(met.pure > 1000, has, "{met:?}");
        }
        assert!(met.interrupts > 100 && met.breakpoints > 100 && met.yields > 100);
        assert!(met.begun > 1000 || !timed || exact, "{met:?}");
    }
}
