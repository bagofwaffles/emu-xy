//! Cores that run ahead of the machine's time (`Cpu::run_ahead`, `docs/translator.md`, "Running
//! ahead") leave what they leave turn by turn, on the timed translator: two cores on system buses,
//! random programs of loads, stores, device accesses and branches, a link between them whose
//! events move a pin and, where a core has let them, write its RAM and interrupt it.
#![cfg(not(any(feature = "timing-data", feature = "timing-fetch")))]

use bus::{CoreId, Device, DeviceCtx, DeviceId, FiredEvent, Machine, MemoryMap, MmrRead, MmrWrite};
use bus::{Progress, Range, SystemBus};
use cpu_api::snap::SnapWrite;
use cpu_api::{Bus, Cpu, Ivg, Width};
use cpu_bf::timing::{CalibrationStatus, RuleId, TimingConfig};
use cpu_bf::translate::Translator;
use rom::{RomCore, RomModel};
use std::cell::{Cell, RefCell};
use std::io::{Read, Write};
use std::rc::Rc;

const CODE: u32 = 0x11a0_0000;
const HANDLER: u32 = CODE + 0x4000;
const FAULTS: u32 = HANDLER + 0x100;
const DATA: u32 = 0x1180_0000;
const L2: u32 = 0x0800_0000;
const DDR: u32 = 0x8000_0000;
const FLASH: u32 = 0x4000_0000;
/// No memory there.
const NOTHING: u32 = 0x5000_0000;
const PORT: u32 = 0x2004_3000;
/// Registers no device claims.
const PLAIN: u32 = 0x2004_5000;
/// The port's: set the other core's pin some ns from now; let the link in; what the pin shows;
/// an event of its own; how many of these came; the time.
const LINK: u32 = 0;
const OPEN: u32 = 4;
const PIN: u32 = 8;
const TIMER: u32 = 0xc;
const COUNT: u32 = 0x10;
const TIME: u32 = 0x14;
const FROM_LINK: u64 = 1 << 40;

type Log = Rc<RefCell<Vec<(u8, u64, u32, u64)>>>;

struct Port {
    log: Log,
    open: Rc<Cell<bool>>,
    pin: u64,
    count: u64,
}

impl Device for Port {
    fn name(&self) -> &str {
        "port"
    }
    fn claims(&self) -> Vec<Range> {
        vec![Range::new(PORT, 0x40), Range::new(FLASH, 0x40)]
    }
    fn reset(&mut self, _ctx: &mut DeviceCtx<'_>) {}
    fn steady_read(&self, addr: u32, _w: Width) -> bool {
        matches!(addr.wrapping_sub(PORT), PIN | COUNT)
    }
    fn read(&mut self, ctx: &mut DeviceCtx<'_>, addr: u32, _w: Width) -> MmrRead {
        if addr == FLASH {
            return MmrRead::Value(0x55);
        }
        MmrRead::Value(match addr - PORT {
            PIN => self.pin,
            COUNT => self.count,
            TIME => ctx.now_ns(),
            _ => return MmrRead::Backing,
        })
    }
    fn write(&mut self, ctx: &mut DeviceCtx<'_>, addr: u32, _w: Width, v: u64) -> MmrWrite {
        let e = (ctx.core().0, ctx.now_ns(), addr, v);
        self.log.borrow_mut().push(e);
        match addr - PORT {
            LINK => {
                let to = CoreId(1 - ctx.core().0);
                ctx.schedule_for(to, DeviceId(0), v % 2000, FROM_LINK | v);
            }
            OPEN => self.open.set(v & 1 != 0),
            TIMER => {
                ctx.schedule(1 + v % 3000, v);
            }
            _ => {}
        }
        MmrWrite::Backing
    }
    fn event(&mut self, ctx: &mut DeviceCtx<'_>, token: u64) {
        if token & FROM_LINK != 0 {
            self.pin += 1;
            if !self.open.get() {
                return;
            }
        } else {
            self.count += 1;
        }
        let v = (self.pin << 8 | self.count).to_le_bytes();
        ctx.ram_write(DATA + 32, &v).unwrap();
        ctx.set_irq(Ivg::SEC, true);
        ctx.set_irq(Ivg::SEC, false);
    }
    fn snapshot(&self, w: &mut dyn Write) -> std::io::Result<()> {
        w.put_u64(self.pin)?;
        w.put_u64(self.count)
    }
    fn restore(&mut self, _r: &mut dyn Read) -> std::io::Result<()> {
        Ok(())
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

/// `Rr = [Pp + 4 * k]`.
fn load(r: u64, p: u16, k: u64) -> u16 {
    0xa000 | (k as u16) << 6 | p << 3 | r as u16
}

/// `[Pp + 4 * k] = Rr`.
fn store(r: u64, p: u16, k: u64) -> u16 {
    0xb000 | (k as u16) << 6 | p << 3 | r as u16
}

/// An instruction with an access to DDR, which has a price, and one of the flash window, L1 or a
/// register, in the order that pinned code prices at once (a priced access before a register's:
/// `docs/translator.md`, "Running ahead"); an access of no memory; or a loop that waits for
/// the pin.
fn wide(r: &mut Rng, code: &mut Vec<u16>) {
    let (a, b) = (r.below(4), 4 + r.below(3));
    match r.below(8) {
        0..=4 => {
            let (p, i) = match r.below(6) {
                0 => (load(a, 0, u64::from(PIN / 4)), 2),
                1 => (store(a, 3, r.below(8)), 2),
                2 => (store(a, 4, r.below(16)), r.below(2)),
                _ => (load(a, 4, r.below(16)), r.below(2)),
            };
            // MNOP || p || Rb = [Ii]
            code.extend([0xc803, 0x1800, p, 0x9d00 | (i as u16) << 3 | b as u16]);
        }
        5 | 6 => code.push(load(a, 5, r.below(4))),
        _ => {
            // R0 = [P0 + PIN]; CC = BITTST(R0, 0); IF !CC JUMP to the load
            code.extend([load(0, 0, u64::from(PIN / 4)), 0x4900, 0x1000 | 0x3fe]);
        }
    }
}

/// A call of a routine of the boot ROM: an addition, a conversion, a division, or a copy between L1,
/// L2 and the port, whose registers it writes byte by byte.
fn rom_call(r: &mut Rng, code: &mut Vec<u16>) {
    let to: u32 = match r.below(5) {
        0 => 0x0402_18e2,
        1 => 0x0402_0fd8,
        2 => 0x0402_0b84,
        _ => {
            // R0 = Pa; R1 = Pb; R2 = 4 (X)
            let (a, b) = [(1, 2), (2, 1), (0, 1), (1, 0), (3, 1)][r.below(5) as usize];
            code.extend([0x3040 | a, 0x3048 | b, 0x6022]);
            if a == 0 && r.below(2) == 0 {
                // R0 += TIMER
                code.push(0x6400 | (TIMER as u16) << 3);
            }
            0x0402_01c4
        }
    };
    // CALL.A
    code.extend([0xde00, (to >> 16) as u16, to as u16, 0]);
}

/// Blocks of a few instructions in a ring: P0 the port, P1 L1 data, P2 L2, P3 plain registers. An
/// access to a register comes once in about `rare` instructions; `long`: blocks of up to so many;
/// `calls`: with calls of the boot ROM.
fn program(r: &mut Rng, rare: u64, long: u64, with_wide: bool, calls: bool) -> Vec<u16> {
    let mut code = Vec::new();
    for _ in 0..6 + r.below(20) {
        if calls && r.below(2) == 0 {
            rom_call(r, &mut code);
        }
        for _ in 0..r.below(long) {
            if with_wide && r.below(6) == 0 {
                wide(r, &mut code);
                continue;
            }
            if r.below(rare) != 0 {
                code.push(match r.below(6) {
                    0 => load(r.below(8), 1, r.below(16)),
                    1 => store(r.below(8), 1, r.below(16)),
                    2 => load(r.below(8), 2, r.below(16)),
                    3 => store(r.below(8), 2, r.below(16)),
                    4 => 0,
                    // R += imm7
                    _ => 0x6400 | (r.below(128) as u16) << 3 | r.below(8) as u16,
                });
                continue;
            }
            let k = |a: u32| u64::from(a / 4);
            code.push(match r.below(12) {
                0..=2 => store(r.below(8), 0, k(LINK)),
                3 => store(r.below(8), 0, k(OPEN)),
                4 => store(r.below(8), 0, k(TIMER)),
                5 | 6 => load(r.below(8), 0, k(PIN)),
                7 | 8 => load(r.below(8), 0, k(COUNT)),
                9 => load(r.below(8), 0, k(TIME)),
                10 => load(r.below(8), 3, r.below(8)),
                _ => store(r.below(8), 3, r.below(8)),
            });
        }
        if r.below(3) != 0 {
            // CC = BITTST(Rr, bit); IF CC JUMP over one or two of what follows
            code.push(0x4900 | (r.below(6) as u16) << 3 | r.below(8) as u16);
            code.push(0x1800 | (2 + r.below(2) as u16));
            code.extend([0, 0x6409]);
        }
    }
    // JUMP.S to the start
    let back = -(code.len() as i32);
    code.push(0x2000 | (back as u16 & 0xfff));
    code
}

#[derive(Clone, Debug)]
struct Spec {
    seed: u64,
    rare: u64,
    long: u64,
    pinned: bool,
    /// The cores as the board has them, the boot ROM's model around the translator.
    rom: bool,
    /// With calls of the boot ROM (`rom`).
    calls: bool,
    quantum: u64,
    overrun: u64,
    /// With what [`wide`] makes.
    wide: bool,
    turns: u64,
    pieces: Vec<u64>,
}

struct Done {
    log: Vec<(u8, u64, u32, u64)>,
    events: Vec<(u64, u64)>,
    snaps: Vec<Vec<u8>>,
    regs: Vec<String>,
    executed: Vec<u64>,
    joins: bus::JoinStats,
    /// The boot ROM's services that did not end the core's run.
    inline: u64,
}

/// `served`: the boot ROM's services in the core's run (`Cpu::set_trap_service`).
fn core(s: &Spec, i: u8, r: &mut Rng, served: bool) -> (Box<dyn Cpu>, SystemBus) {
    let mut bus = SystemBus::new(CoreId(i), MemoryMap::bf703_with_ddr(0x10000));
    for (k, p) in program(r, s.rare, s.long, s.wide, s.calls)
        .iter()
        .enumerate()
    {
        bus.write(CODE + 2 * k as u32, Width::B2, u64::from(*p))
            .unwrap();
    }
    // R7 += 1; RTI
    for (k, p) in [0x640fu64, 0x0011].iter().enumerate() {
        bus.write(HANDLER + 2 * k as u32, Width::B2, *p).unwrap();
    }
    // R7 = RETX; R7 += 2; RETX = R7; RTX
    for (k, p) in [0x31fcu64, 0x6417, 0x3e27, 0x0012].iter().enumerate() {
        bus.write(FAULTS + 2 * k as u32, Width::B2, *p).unwrap();
    }
    let mut t = Translator::new();
    t.set_tier_after(1 + r.below(3) as u32);
    t.set_pinned(s.pinned);
    let mut c = TimingConfig::new();
    c.block_mode = true;
    // Pinned code does not charge the exit of an RTX, the other tiers do: which tier runs the
    // handler shows in the cycles, with single turns too (a wait loop's witness is enough).
    if s.wide {
        c.set_override(RuleId::Rtx, 0, CalibrationStatus::Unknown);
    }
    t.keep_timing_model(c);
    t.reset(CODE);
    t.interp_mut().cec_mut().evt[11] = HANDLER;
    t.interp_mut().cec_mut().evt[3] = FAULTS;
    if s.wide {
        // Everything granted, and all but the core's own cacheable (L1DM_DCPLB_DFLT, L1DM_DCTL).
        let m = t.interp_mut().mmu_mut();
        m.write(0x1fc0_0010, 0xff1);
        m.write(0x1fc0_0004, 2);
    }
    let g = t.regs_mut();
    g.ipend = 1 << 15;
    g.imask |= 1 << 11;
    g.p = [PORT, DATA, L2, PLAIN, DDR + 0x100, NOTHING];
    g.i[..3].copy_from_slice(&[FLASH, DATA + 64, DDR + 0x200]);
    g.r = std::array::from_fn(|_| r.below(1 << 32) as u32);
    let c: Box<dyn Cpu> = if s.rom {
        let mut c = RomCore::new(Box::new(t), RomModel::new());
        if !served {
            c.inner_mut().set_trap_service(None);
        }
        Box::new(c)
    } else {
        Box::new(t)
    };
    (c, bus)
}

fn run(s: &Spec, ahead: bool, served: bool) -> Done {
    let mut r = Rng(s.seed);
    let log = Log::default();
    let mut m = Machine::new(s.quantum);
    m.set_overrun(s.overrun);
    let mut open = Vec::new();
    for i in 0..2u8 {
        let (cpu, mut bus) = core(s, i, &mut r, served);
        open.push(Rc::new(Cell::new(false)));
        bus.add_device(Box::new(Port {
            log: log.clone(),
            open: open[i as usize].clone(),
            pin: 0,
            count: 0,
        }))
        .unwrap();
        m.add_core(cpu, bus, 400_000_000);
    }
    let events = Rc::new(RefCell::new(Vec::new()));
    let l = events.clone();
    m.set_event_hook(Some(Box::new(move |e: &FiredEvent| {
        l.borrow_mut().push((e.time, e.token));
    })));
    let (mut snaps, mut regs) = (Vec::new(), Vec::new());
    for &until in &s.pieces {
        while m.now_ns() < until {
            if ahead && m.may_run_ahead() {
                m.run_ahead(until, u64::MAX, &[!open[0].get(), !open[1].get()]);
            }
            let left = (until - m.now_ns() - 1) / s.quantum;
            m.set_turns(if ahead && m.follower_parked() {
                s.turns.min(left)
            } else {
                0
            });
            assert!(matches!(m.run_quantum(), Progress::Ran));
        }
        let mut snap = Vec::new();
        m.snapshot(&mut snap).unwrap();
        snaps.push(snap);
        regs.push(format!(
            "{:?} {:?}",
            m.cpu(CoreId(0)).regs(),
            m.cpu(CoreId(1)).regs()
        ));
    }
    let (l, e) = (log.borrow().clone(), events.borrow().clone());
    Done {
        log: l,
        events: e,
        snaps,
        regs,
        executed: m.stats().executed.clone(),
        joins: m.join_stats(),
        inline: (0..2).map(|i| services_inline(m.cpu(CoreId(i)))).sum(),
    }
}

fn services_inline(c: &dyn Cpu) -> u64 {
    let rom = c.as_any().downcast_ref::<RomCore>();
    rom.and_then(|c| c.inner().as_any().downcast_ref::<Translator>())
        .map_or(0, |t| t.stats.rom_inline)
}

fn compare(s: &Spec) -> bus::JoinStats {
    let (one, many) = (run(s, false, true), run(s, true, true));
    same(s, &one, &many);
    many.joins
}

fn same(s: &Spec, one: &Done, many: &Done) {
    let same = one.log.iter().zip(&many.log).take_while(|(a, b)| a == b);
    let k = same.count();
    assert!(
        one.log.len() == k && many.log.len() == k,
        "write {k} differs: in turns {:?}, ahead {:?}: {s:?}",
        one.log.get(k),
        many.log.get(k)
    );
    let k = one
        .events
        .iter()
        .zip(&many.events)
        .take_while(|(a, b)| a == b)
        .count();
    assert!(
        one.events.len() == k && many.events.len() == k,
        "event {k} differs: in turns {:?}, ahead {:?}: {s:?}",
        &one.events[k.saturating_sub(1)..(k + 3).min(one.events.len())],
        &many.events[k.saturating_sub(1)..(k + 3).min(many.events.len())]
    );
    assert_eq!(one.regs, many.regs, "{s:?}");
    assert!(one.snaps == many.snaps, "the snapshots differ: {s:?}");
    assert_eq!(one.executed, many.executed, "{s:?}");
}

#[test]
fn cores_ahead_leave_what_their_turns_leave() {
    let (mut leads, mut cycles, mut all) = (0, 0, 0);
    // The last one tells what the others do not: a rest that is left again with nothing done.
    for seed in (0..30).chain(10_000..10_015).chain([10_519]) {
        let mut r = Rng(!seed);
        let s = Spec {
            seed,
            rare: [3, 12, 60][r.below(3) as usize],
            long: [3, 9, 40, 90][r.below(4) as usize],
            pinned: r.below(8) != 0,
            rom: r.below(2) == 0,
            calls: false,
            quantum: [50, 50, 100, 1000][r.below(4) as usize],
            overrun: [5, 20, 20, 90][r.below(4) as usize],
            wide: seed >= 10_000,
            turns: [0, 5000][r.below(2) as usize],
            pieces: vec![3000 + r.below(100), 20_000 + r.below(9000), 50_000],
        };
        let j = compare(&s);
        if s.wide && j.leads > 0 {
            // Much waiting and many exceptions: fewer cycles ahead.
            continue;
        }
        leads += j.leads;
        cycles += j.lead_cycles;
        all += 40_000;
    }
    eprintln!("{leads} runs ahead, {cycles} cycles of {all}");
    if cfg!(all(target_os = "macos", target_arch = "aarch64")) {
        assert!(cycles > all / 10, "{leads} runs ahead, {cycles} of {all}");
    } else {
        // Only the pinned tier runs ahead.
        assert_eq!(leads, 0);
    }
}

/// Programs that call the boot ROM: the services in the core's run or ending it, in turns and ahead,
/// all the same. A run ahead stops at a service.
#[test]
fn services_of_the_boot_rom_leave_what_they_leave_outside_the_run() {
    let (mut inline, mut cycles) = (0, 0);
    for seed in 20_000..20_030 {
        let mut r = Rng(!seed);
        let s = Spec {
            seed,
            rare: [3, 12, 60][r.below(3) as usize],
            long: [3, 9, 40][r.below(3) as usize],
            pinned: r.below(8) != 0,
            rom: true,
            calls: true,
            quantum: [50, 50, 100, 1000][r.below(4) as usize],
            overrun: [5, 20, 20, 90][r.below(4) as usize],
            wide: false,
            turns: [0, 5000][r.below(2) as usize],
            pieces: vec![3000 + r.below(100), 20_000 + r.below(9000), 50_000],
        };
        let outside = run(&s, false, false);
        assert_eq!(outside.inline, 0);
        for ahead in [false, true] {
            let d = run(&s, ahead, true);
            same(&s, &outside, &d);
            inline += d.inline;
            cycles += d.joins.lead_cycles;
        }
        same(&s, &outside, &run(&s, true, false));
    }
    eprintln!("{inline} services in the run, {cycles} cycles ahead");
    assert!(inline > 1000);
    if cfg!(all(target_os = "macos", target_arch = "aarch64")) {
        assert!(cycles > 10_000);
    }
}

/// One core whose program is `code`, on the timed translator, run for `turns` turns of 20 cycles.
#[cfg(all(target_os = "macos", target_arch = "aarch64"))]
fn one(code: &[u16], tier_after: u32, turns: u32) -> (Translator, SystemBus) {
    let mut bus = SystemBus::new(CoreId(0), MemoryMap::bf703_with_ddr(0x10000));
    for (at, code) in [(CODE, code), (HANDLER, &[0x640f, 0x0011])] {
        for (k, p) in code.iter().enumerate() {
            bus.write(at + 2 * k as u32, Width::B2, u64::from(*p))
                .unwrap();
        }
    }
    let mut t = Translator::new();
    t.set_tier_after(tier_after);
    t.set_pinned(true);
    let mut c = TimingConfig::new();
    c.block_mode = true;
    t.keep_timing_model(c);
    t.reset(CODE);
    t.interp_mut().cec_mut().evt[11] = HANDLER;
    let g = t.regs_mut();
    g.ipend = 1 << 15;
    g.imask |= 1 << 11;
    g.p[3] = PLAIN;
    for _ in 0..turns {
        turn(&mut t, &mut bus, 20);
    }
    (t, bus)
}

#[cfg(all(target_os = "macos", target_arch = "aarch64"))]
fn turn(t: &mut Translator, bus: &mut SystemBus, cycles: u64) -> u64 {
    t.run(bus, cpu_api::Budget::cycles(cycles).with_overrun(20))
        .0
}

/// `JUMP.S` from the halfword at `from` to the one at `to`.
#[cfg(all(target_os = "macos", target_arch = "aarch64"))]
fn jump(from: usize, to: usize) -> u16 {
    0x2000 | ((to as i32 - from as i32) & 0xfff) as u16
}

/// What a run ahead says of the places where a turn may have ended (`Ahead`), against turns of
/// every length from the same place. Blocks as long as they can be end at no stop point.
#[test]
#[cfg(all(target_os = "macos", target_arch = "aarch64"))]
fn a_run_ahead_tells_where_turns_end() {
    // R1 += 1 many times, and back.
    let mut code = vec![0x6409; 150];
    code.push(jump(150, 0));
    let (mut over_at_a_cut, mut past_one) = (0, 0);
    for start in [40, 43] {
        for cycles in [90, 260] {
            let (mut t, mut bus) = one(&code, 1, start);
            let a = t.run_ahead(&mut bus, cycles, 0, None).unwrap();
            let cuts: Vec<u64> = a.cuts.into_iter().flatten().collect();
            for n in 1..=a.used {
                let (mut t, mut bus) = one(&code, 1, start);
                let end = turn(&mut t, &mut bus, n);
                let at = format!("a turn of {n} from {start}: {end}, {a:?}");
                if n <= a.stop {
                    assert!(end <= a.stop, "{at}");
                } else if let Some(&cut) = cuts.iter().find(|&&cut| n + 20 <= cut) {
                    assert_eq!(end, cut, "{at}");
                    over_at_a_cut += 1;
                } else {
                    assert!(end >= a.used && !cuts.contains(&end), "{at}");
                    past_one += u32::from(!cuts.is_empty());
                }
            }
        }
    }
    assert!(over_at_a_cut > 20 && past_one > 20);
}

/// An interrupt that comes while a core stands before an access at a block's start is taken first,
/// as at the start of the turn that comes to that place, and the block's start does not count.
#[test]
#[cfg(all(target_os = "macos", target_arch = "aarch64"))]
fn an_interrupt_where_a_core_stands_comes_first() {
    // R1 += 1 a few times, on to a store of a register and CSYNC, and back.
    let mut code = vec![0x6409; 30];
    code.push(jump(30, 31));
    code.extend([store(0, 3, 0), 0x0023, 0x6409, 0x6409, jump(35, 0)]);
    let (mut stood, mut first) = (0, 0);
    for tier_after in [1, 2, 3, 5] {
        for turns in 0..24 {
            let (mut t, mut bus) = one(&code, tier_after, turns);
            let Some(a) = t.run_ahead(&mut bus, 400, 0, None) else {
                continue;
            };
            if t.regs().pc != CODE + 62 || a.stop != a.used || a.used == 0 {
                continue;
            }
            stood += 1;
            let (mut o, mut other) = one(&code, tier_after, turns);
            let n = turn(&mut o, &mut other, a.used);
            assert_eq!((n, o.regs().pc), (a.used, CODE + 62));
            for (t, bus) in [(&mut t, &mut bus), (&mut o, &mut other)] {
                t.raise(Ivg::SEC);
                turn(t, bus, 1);
            }
            // (R7: the handler's)
            first += u32::from(t.regs().r[7] == 1);
            for k in 0..60 {
                assert_eq!(
                    turn(&mut t, &mut bus, 20),
                    turn(&mut o, &mut other, 20),
                    "turn {k} after {turns}, tier after {tier_after}"
                );
                assert_eq!(format!("{:?}", t.regs()), format!("{:?}", o.regs()));
            }
        }
    }
    assert!(stood > 20 && first == stood, "{stood}, {first}");
}
