//! Turns that begin where the one before stopped (`Turns::from_stop`): given at once they leave
//! what the same turns leave one by one, that is the registers, the accesses and their times, the
//! place where each run ended, and the whole snapshot. So do the runs that the machine hands over
//! without a call of the core (`Bus::next_run`), and the routines behind a trap that take cycles
//! (`ServiceOutcome::Took`).
#![cfg(all(target_os = "macos", target_arch = "aarch64"))]

use cpu_api::{
    Budget, Bus, BusFault, Cpu, Exit, IrqLines, RamWindow, ServiceOutcome, TrapSlot, Traps, Turns,
    Width,
};
use cpu_bf::timing::TimingConfig;
use cpu_bf::translate::Translator;

const CODE_BASE: u32 = 0x11a0_0000;
const CODE_LEN: u32 = 0x1_0000;
const MMR: u32 = 0x2000_3000;

/// RAM for the code, and one register that counts its reads.
struct Board {
    ram: *mut u8,
    now: u64,
    /// When each read was made.
    reads: Vec<u64>,
    /// This read, counted from 1, ends the turns; this one the run.
    over_at: usize,
    stop_at: usize,
    seen_over: bool,
    seen_stop: bool,
    /// The cycles of the runs that `next_run` still has.
    runs: std::vec::IntoIter<u64>,
    /// Where each run began.
    starts: Vec<u64>,
}

impl Board {
    fn new(over_at: usize, stop_at: usize) -> Board {
        // SAFETY: a fresh private mapping, of which one range becomes usable; it is never
        // unmapped, for a test's process ends soon.
        let ram = unsafe {
            let flags = libc::MAP_PRIVATE | libc::MAP_ANON | libc::MAP_NORESERVE;
            let base = libc::mmap(std::ptr::null_mut(), 1 << 32, libc::PROT_NONE, flags, -1, 0);
            assert_ne!(base, libc::MAP_FAILED);
            let ram = base.cast::<u8>().add(CODE_BASE as usize);
            let all = libc::PROT_READ | libc::PROT_WRITE;
            assert_eq!(libc::mprotect(ram.cast(), CODE_LEN as usize, all), 0);
            ram
        };
        Board {
            ram,
            now: 0,
            reads: Vec::new(),
            over_at,
            stop_at,
            seen_over: false,
            seen_stop: false,
            runs: Vec::new().into_iter(),
            starts: Vec::new(),
        }
    }

    fn begin(&mut self) {
        (self.seen_over, self.seen_stop) = (false, false);
    }
}

impl Bus for Board {
    fn read(&mut self, addr: u32, width: Width) -> Result<u64, BusFault> {
        let n = width.bytes() as usize;
        let at = addr.wrapping_sub(CODE_BASE) as usize;
        if at + n <= CODE_LEN as usize {
            let mut b = [0u8; 8];
            // SAFETY: inside the range that `new` opened.
            unsafe { b.as_mut_ptr().copy_from(self.ram.add(at), n) };
            return Ok(u64::from_le_bytes(b));
        }
        if addr != MMR {
            return Err(BusFault::Unmapped { addr });
        }
        self.reads.push(self.now);
        self.seen_over |= self.reads.len() == self.over_at;
        self.seen_stop |= self.reads.len() == self.stop_at;
        Ok(self.reads.len() as u64)
    }
    fn write(&mut self, addr: u32, _: Width, _: u64) -> Result<(), BusFault> {
        Err(BusFault::Unmapped { addr })
    }
    fn fetch(&mut self, addr: u32, width: Width) -> Result<u64, BusFault> {
        self.read(addr, width)
    }
    fn poll_irq(&mut self) -> Option<IrqLines> {
        None
    }
    fn yield_requested(&mut self) -> bool {
        self.seen_stop
    }
    fn turns_over(&mut self) -> bool {
        self.seen_over || self.seen_stop
    }
    fn next_run(&mut self, _: u32, n: u64, turns: &mut Turns) -> bool {
        // now and then none is at hand
        if self.starts.len().is_multiple_of(100) {
            return false;
        }
        let Some(cycles) = self.runs.next() else {
            return false;
        };
        self.starts.push(self.now);
        self.begin();
        *turns = Turns {
            from_stop: true,
            end: n + cycles,
            ..Turns::default()
        };
        true
    }
    fn elapse(&mut self, cycles: u64) {
        self.now += cycles;
    }
    fn ram_windows(&mut self, sink: &mut dyn FnMut(RamWindow)) {
        // SAFETY: the range lives as long as the process.
        sink(unsafe { RamWindow::new(CODE_BASE, CODE_LEN, self.ram, true) });
    }
    fn ram_epoch(&self) -> Option<u64> {
        Some(1)
    }
}

/// `R1 += 1; NOP; NOP; JUMP`, with a read of the register before it or without.
fn machine(reads: bool, over_at: usize, stop_at: usize) -> (Translator, Board) {
    let code: &[u16] = if reads {
        &[0x9100, 0x6409, 0, 0, 0x2ffc]
    } else {
        &[0x6409, 0, 0, 0x2ffd]
    };
    let board = Board::new(over_at, stop_at);
    let bytes: Vec<u8> = code.iter().flat_map(|h| h.to_le_bytes()).collect();
    // SAFETY: a few bytes at the start of the range.
    unsafe { board.ram.copy_from(bytes.as_ptr(), bytes.len()) };
    let mut t = Translator::new();
    t.keep_timing_model(TimingConfig::new());
    t.set_tier_after(1);
    t.reset(CODE_BASE);
    t.regs_mut().p[0] = MMR;
    (t, board)
}

const LIMIT: u64 = 40_000;

/// Runs of `step` cycles, each from where the last one stopped, while they end before `LIMIT`.
/// Where each began, as far as the core says it (`together`: only the last one of a call).
fn drive(t: &mut Translator, b: &mut Board, step: u64, together: bool) -> (Vec<u64>, u64) {
    let (mut starts, mut calls) = (vec![], 0);
    while b.now + step < LIMIT {
        let from = b.now;
        b.begin();
        calls += 1;
        let budget = Budget::cycles(step).with_overrun(48);
        let exit = if together {
            let mut turns = Turns {
                step,
                from_stop: true,
                left: LIMIT - 1 - from - step,
                end: step,
                ..Turns::default()
            };
            let (_, exit) = t.run_turns(b, budget, &mut turns);
            assert!(from + turns.end < LIMIT);
            starts.push(from + turns.end - step);
            exit
        } else {
            starts.push(from);
            t.run(b, budget).1
        };
        assert_eq!(exit, Exit::Budget);
    }
    (starts, calls)
}

fn snapshot(t: &Translator) -> Vec<u8> {
    let mut v = Vec::new();
    t.snapshot(&mut v).unwrap();
    v
}

#[test]
fn turns_from_the_stop_leave_what_single_runs_leave() {
    const NEVER: usize = usize::MAX;
    for (reads, over_at, stop_at) in [
        (false, NEVER, NEVER),
        (true, NEVER, NEVER),
        (true, 1, NEVER),
        (true, 40, NEVER),
        (true, NEVER, 1),
        (true, NEVER, 333),
        (true, 700, 701),
    ] {
        for step in [1, 7, 20, 133, 800] {
            let what = format!("reads {reads}, over {over_at}, stop {stop_at}, step {step}");
            let (mut a, mut ba) = machine(reads, over_at, stop_at);
            let (mut b, mut bb) = machine(reads, over_at, stop_at);
            let (single, runs) = drive(&mut a, &mut ba, step, false);
            let (joined, calls) = drive(&mut b, &mut bb, step, true);
            assert_eq!(ba.now, bb.now, "{what}: the time");
            assert_eq!(ba.reads, bb.reads, "{what}: the accesses");
            assert_eq!(a.regs(), b.regs(), "{what}: the registers");
            assert!(snapshot(&a) == snapshot(&b), "{what}: the snapshots");
            for at in &joined {
                assert!(single.contains(at), "{what}: a turn began at {at}");
            }
            assert_eq!(single.last(), joined.last(), "{what}: the last turn");
            assert!(calls * 10 < runs, "{what}: {calls} calls for {runs} turns");
        }
    }
}

#[test]
fn runs_handed_over_leave_what_single_runs_leave() {
    const NEVER: usize = usize::MAX;
    for (reads, stop_at) in [(false, NEVER), (true, NEVER), (true, 1), (true, 333)] {
        let what = format!("reads {reads}, stop {stop_at}");
        // of 1 to 997 cycles, in no order
        let runs: Vec<u64> = (1..5000u64).map(|k| k * k * 7919 % 997 + 1).collect();
        let (mut a, mut ba) = machine(reads, NEVER, stop_at);
        let (mut b, mut bb) = machine(reads, NEVER, stop_at);
        for &cycles in &runs {
            ba.starts.push(ba.now);
            ba.begin();
            let budget = Budget::cycles(cycles).with_overrun(48);
            assert_eq!(a.run(&mut ba, budget).1, Exit::Budget);
        }
        bb.runs = runs.clone().into_iter();
        let mut calls = 0;
        while let Some(cycles) = bb.runs.next() {
            bb.starts.push(bb.now);
            bb.begin();
            calls += 1;
            let mut turns = Turns {
                from_stop: true,
                end: cycles,
                ..Turns::default()
            };
            let budget = Budget::cycles(cycles).with_overrun(48);
            assert_eq!(b.run_turns(&mut bb, budget, &mut turns).1, Exit::Budget);
        }
        assert_eq!(ba.now, bb.now, "{what}: the time");
        assert_eq!(ba.starts, bb.starts, "{what}: the runs");
        assert_eq!(ba.reads, bb.reads, "{what}: the accesses");
        assert_eq!(a.regs(), b.regs(), "{what}: the registers");
        assert!(snapshot(&a) == snapshot(&b), "{what}: the snapshots");
        assert_eq!(calls, runs.len().div_ceil(100), "{what}: the calls");
    }
}

const TRAP: u32 = CODE_BASE + 0x8000;

/// The routine behind the trap: a sum, in as many cycles as its count of calls says.
fn routine(r: &mut cpu_api::Regs) -> u64 {
    r.r[0] = r.r[0].wrapping_add(r.r[1]);
    r.r[2] += 1;
    r.pc = r.rets;
    [20, 1, 300, 7][r.r[2] as usize % 4]
}

/// `R1 += 1; CALL TRAP; NOP; JUMP`, with a read of the register before the call or without, and
/// with the cycle counter on.
fn calling(reads: bool, inside: bool) -> (Translator, Board) {
    let code: &[u16] = if reads {
        &[0x6409, 0x9103, 0xe300, 0x3ffe, 0, 0x2ffb]
    } else {
        &[0x6409, 0, 0xe300, 0x3ffe, 0, 0x2ffb]
    };
    let (mut t, board) = machine(false, usize::MAX, usize::MAX);
    let bytes: Vec<u8> = code.iter().flat_map(|h| h.to_le_bytes()).collect();
    // SAFETY: a few bytes at the start of the range, before the first run.
    unsafe { board.ram.copy_from(bytes.as_ptr(), bytes.len()) };
    t.set_traps(TrapSlot::Rom, Traps::range(TRAP, TRAP + 2));
    t.regs_mut().syscfg |= 2;
    if inside {
        assert!(t.set_trap_service(Some(Box::new(|r, _| {
            assert_eq!(r.pc, TRAP);
            ServiceOutcome::Took(routine(r))
        }))));
    }
    (t, board)
}

#[test]
fn a_routine_that_takes_cycles_leaves_what_its_owner_leaves() {
    for reads in [false, true] {
        for step in [1, 7, 20, 133, 800] {
            let what = format!("reads {reads}, step {step}");
            let (mut a, mut ba) = calling(reads, false);
            let (mut b, mut bb) = calling(reads, true);
            // the owner: it serves, and runs the core on with what is left of the turn
            let (mut starts, mut calls) = (vec![0], 0);
            let mut end = step;
            loop {
                let budget = Budget::cycles(end - ba.now).with_overrun(48);
                match a.run(&mut ba, budget).1 {
                    Exit::Breakpoint(TRAP) => {
                        let cycles = routine(a.regs_mut());
                        a.advance_idle(cycles);
                        ba.elapse(cycles);
                        calls += 1;
                    }
                    exit => assert_eq!(exit, Exit::Budget),
                }
                if ba.now >= end {
                    if ba.now + step >= LIMIT {
                        break;
                    }
                    starts.push(ba.now);
                    end = ba.now + step;
                }
            }
            // with the routine inside: a few of the calls still end the run, while the core looks
            // whether the loop only waits
            let (mut end, mut outside) = (step, 0);
            loop {
                let from = bb.now;
                let mut turns = Turns {
                    step,
                    from_stop: true,
                    left: LIMIT - 1 - end,
                    end: end - from,
                    ..Turns::default()
                };
                let budget = Budget::cycles(turns.end).with_overrun(48);
                let exit = b.run_turns(&mut bb, budget, &mut turns).1;
                end = from + turns.end;
                if exit != Exit::Breakpoint(TRAP) {
                    assert_eq!(exit, Exit::Budget, "{what}");
                    break;
                }
                let cycles = routine(b.regs_mut());
                b.advance_idle(cycles);
                bb.elapse(cycles);
                outside += 1;
                if bb.now >= end {
                    if bb.now + step >= LIMIT {
                        break;
                    }
                    end = bb.now + step;
                }
            }
            assert_eq!(ba.now, bb.now, "{what}: the time");
            assert_eq!(Some(&(end - step)), starts.last(), "{what}: the last turn");
            assert_eq!(ba.reads, bb.reads, "{what}: the accesses");
            assert_eq!(a.regs(), b.regs(), "{what}: the registers");
            assert!(snapshot(&a) == snapshot(&b), "{what}: the snapshots");
            assert_eq!(b.stats.rom_inline + outside, calls, "{what}: the calls");
            assert!(calls > 200, "{what}: {calls} calls");
            assert!(outside * 4 < calls, "{what}: {outside} of {calls} outside");
        }
    }
}
