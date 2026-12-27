//! The Blackfin core of `cpu-bf` behind the C interface of `machine/fast/fast.h`, which says
//! what each function does.
//!
//! The machine is in C: its registers of peripherals, its events and its time. This crate
//! gives it one [`Translator`] and the [`Bus`] that the core sees: RAM through host pointers,
//! everything else through the two functions of [`Machine`].

use std::cell::Cell;
use std::ffi::c_void;
use std::rc::Rc;

use cpu_api::{
    AccessKind, Budget, Bus, BusFault, Cpu, Exit, HaltReason, Hooks, IrqLines, MemAccess, MmrWord,
    RamWindow, Regs, ServiceOutcome, Strict, TrapSlot, Traps, Turns, Width,
};
use cpu_bf::timing::TimingConfig;
use cpu_bf::translate::Translator;

/// `struct fast_machine`: in C's memory, written by both sides, so only ever reached
/// through its pointer.
#[repr(C)]
pub struct Machine {
    who: *mut c_void,
    clock: *mut u64,
    read: extern "C" fn(*mut c_void, u32, i32) -> u32,
    write: extern "C" fn(*mut c_void, u32, u32, i32),
    level: u32,
    rose: u32,
    lines: u32,
    stop: u32,
    over: u32,
    call: extern "C" fn(*mut c_void, u32, *mut u32) -> i32,
    from: u64,
    next: extern "C" fn(*mut c_void, u32, *mut FastTurns) -> i32,
}

#[repr(C)]
#[derive(Clone, Copy)]
pub struct Window {
    base: u32,
    size: u32,
    host: *mut u8,
    writable: i32,
}

/// An accumulator: bits 0 to 31, 32 to 39.
#[repr(C)]
pub struct Acc {
    w: u32,
    x: u32,
}

/// A hardware loop.
#[repr(C)]
pub struct Loop {
    count: u32,
    top: u32,
    bottom: u32,
}

/// `struct fast_regs`.
#[repr(C)]
pub struct FastRegs {
    pc: u32,
    astat: u32,
    r: [u32; 8],
    p: [u32; 6],
    sp: u32,
    fp: u32,
    usp: u32,
    a: [Acc; 2],
    i: [u32; 4],
    b: [u32; 4],
    l: [u32; 4],
    m: [u32; 4],
    loops: [Loop; 2],
    rets: u32,
    reti: u32,
    retx: u32,
    retn: u32,
    rete: u32,
    syscfg: u32,
    seqstat: u32,
    cycles: [u32; 2],
}

/// `struct fast_stop`.
#[repr(C)]
pub struct Stop {
    pc: u32,
    cause: u32,
    address: u32,
    raised: u32,
}

/// `struct fast_turns`.
#[repr(C)]
#[derive(Clone, Copy, Default)]
pub struct FastTurns {
    end: u64,
    step: u64,
    limit: u64,
    last: u64,
}

/// `enum fast_end`.
#[repr(C)]
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum End {
    Time,
    Idle,
    Trap,
    Exception,
    DoubleFault,
    Emulation,
}

type StepFn = extern "C" fn(*mut c_void, u32, *const u32, u64);
type EnterFn = extern "C" fn(*mut c_void, u32, *const u32);
type WroteFn = extern "C" fn(*mut c_void, u32, i32);

/// How far a run may go past its cycles to end at a branch: ending inside a block costs the
/// host more than these cycles do.
const OVERRUN: u64 = 48;

/// The bus of the core: the machine and its RAM.
struct Board {
    machine: *mut Machine,
    windows: Vec<Window>,
    /// Exceptions since the core began, and how many of them before this run.
    exceptions: *const u32,
    exceptions_before: Rc<Cell<u32>>,
    /// The run, the clock at the start of the core's own, and how far from there it began to go:
    /// further when turns have followed the first.
    turns: FastTurns,
    from: u64,
    first: u64,
}

impl Board {
    fn now(&self) -> u64 {
        // SAFETY: `fast_new`'s caller vouches for the machine and its clock.
        unsafe { *(*self.machine).clock }
    }

    /// The run as the core takes it, from now on.
    fn lend(&mut self) -> Turns {
        let end = self.turns.end.max(self.now() + 1);
        self.first = end - self.from;
        Turns {
            step: self.turns.step,
            from_stop: true,
            left: match self.turns.step {
                0 => 0,
                _ => self.turns.limit.saturating_sub(end + 1),
            },
            end: self.first,
            ..Turns::default()
        }
    }

    /// How far the core has come with it.
    fn took(&mut self, t: &Turns) {
        self.turns.end = self.from + t.end;
        if t.end != self.first {
            self.turns.last = self.turns.end - t.step;
        }
    }

    fn excepted(&self) -> bool {
        // SAFETY: the counter lives in the core, which does not move and is not counting while it
        // asks.
        unsafe { self.exceptions.read() != self.exceptions_before.get() }
    }

    /// The next run from the machine, with the core at `pc`.
    fn next(&mut self, pc: u32) -> bool {
        // SAFETY: as in `ask`.
        !self.excepted()
            && unsafe { ((*self.machine).next)((*self.machine).who, pc, &mut self.turns) != 0 }
    }

    /// The host's address of `addr..addr + n`, if one window has it all.
    #[inline]
    fn ram(&self, addr: u32, n: u32) -> Option<(*mut u8, bool)> {
        self.windows.iter().find_map(|w| {
            let at = addr.wrapping_sub(w.base);
            (at < w.size && n <= w.size - at)
                // SAFETY: inside the window, which `fast_new`'s caller vouches for.
                .then(|| (unsafe { w.host.add(at as usize) }, w.writable != 0))
        })
    }

    /// # Safety
    /// `p` is good for `width` bytes.
    unsafe fn load(p: *const u8, width: Width) -> u64 {
        let mut bytes = [0u8; 8];
        std::ptr::copy_nonoverlapping(p, bytes.as_mut_ptr(), usize::from(width.bytes()));
        u64::from_le_bytes(bytes)
    }

    fn ask(&self, addr: u32, size: i32) -> u32 {
        // SAFETY: the machine lives as long as the core; its fields are plain values that C
        // changes only inside calls such as this one.
        unsafe { ((*self.machine).read)((*self.machine).who, addr, size) }
    }

    fn tell(&self, addr: u32, value: u32, size: i32) {
        // SAFETY: as in `ask`.
        unsafe { ((*self.machine).write)((*self.machine).who, addr, value, size) }
    }
}

impl Bus for Board {
    fn read(&mut self, addr: u32, width: Width) -> Result<u64, BusFault> {
        if let Some((p, _)) = self.ram(addr, u32::from(width.bytes())) {
            // SAFETY: `ram` found the whole access in a window.
            return Ok(unsafe { Self::load(p, width) });
        }
        Ok(match width {
            Width::B8 => {
                u64::from(self.ask(addr, 4)) | u64::from(self.ask(addr.wrapping_add(4), 4)) << 32
            }
            w => u64::from(self.ask(addr, i32::from(w.bytes()))) & w.mask(),
        })
    }

    fn write(&mut self, addr: u32, width: Width, value: u64) -> Result<(), BusFault> {
        match width {
            Width::B8 => {
                self.tell(addr, value as u32, 4);
                self.tell(addr.wrapping_add(4), (value >> 32) as u32, 4);
            }
            w => self.tell(addr, (value & w.mask()) as u32, i32::from(w.bytes())),
        }
        Ok(())
    }

    /// Code is in the windows; the machine is not asked, for the core also looks at what it
    /// may never run.
    fn fetch(&mut self, addr: u32, width: Width) -> Result<u64, BusFault> {
        match self.ram(addr, u32::from(width.bytes())) {
            // SAFETY: `ram` found the whole access in a window.
            Some((p, _)) => Ok(unsafe { Self::load(p, width) }),
            None => Err(BusFault::Unmapped { addr }),
        }
    }

    fn poll_irq(&mut self) -> Option<IrqLines> {
        // SAFETY: as in `ask`.
        unsafe {
            let m = self.machine;
            if (*m).lines == 0 {
                return None;
            }
            let now = IrqLines {
                level: (*m).level as u16,
                rose: (*m).rose as u16,
            };
            (*m).lines = 0;
            (*m).rose = 0;
            Some(now)
        }
    }

    fn yield_requested(&mut self) -> bool {
        // SAFETY: as in `ask`.
        unsafe { (*self.machine).stop != 0 }
    }

    /// An exception ends them too: the machine reports it at the end of its turn.
    fn turns_over(&mut self) -> bool {
        // SAFETY: as in `ask`.
        unsafe { (*self.machine).stop != 0 || (*self.machine).over != 0 || self.excepted() }
    }

    fn next_run(&mut self, pc: u32, _n: u64, turns: &mut Turns) -> bool {
        self.took(turns);
        if !self.next(pc) {
            return false;
        }
        *turns = self.lend();
        true
    }

    fn mmr_word(
        &mut self,
        elapsed: u64,
        addr: u32,
        store: Option<u32>,
    ) -> Result<MmrWord, BusFault> {
        self.elapse(elapsed);
        let value = match store {
            Some(v) => {
                self.tell(addr, v, 4);
                0
            }
            None => self.ask(addr, 4),
        };
        Ok(MmrWord {
            value,
            lines: self.poll_irq(),
        })
    }

    fn elapse(&mut self, cycles: u64) {
        // SAFETY: as in `ask`.
        unsafe { *(*self.machine).clock += cycles }
    }

    fn ram_windows(&mut self, sink: &mut dyn FnMut(RamWindow)) {
        for w in &self.windows {
            // SAFETY: `fast_new`'s caller vouches for the windows as long as the core lives,
            // and no reference to their bytes exists on this side.
            sink(unsafe { RamWindow::new(w.base, w.size, w.host, w.writable != 0) });
        }
    }

    /// The windows never change, and there is one bus for each core.
    fn ram_epoch(&self) -> Option<u64> {
        Some(1)
    }
}

/// `struct fast`.
pub struct Fast {
    core: Translator,
    board: Board,
    stop_at: Option<u32>,
    entries: Vec<u32>,
    enter: Option<EnterFn>,
}

impl Fast {
    fn arm(&mut self) {
        let traps = Traps::addrs(self.entries.iter().copied().chain(self.stop_at));
        if self.core.traps(TrapSlot::Debug) != &traps {
            self.core.set_traps(TrapSlot::Debug, traps);
        }
    }

    /// The core stopped at `pc`: whether the machine did what is there, so that it can go on.
    /// Not after an exception, which the machine reports at the next stop.
    fn called(&mut self, pc: u32) -> bool {
        if self.stop_at == Some(pc)
            || !self.core.traps(TrapSlot::Rom).contains(pc)
            || self.board.excepted()
        {
            return false;
        }
        let r = self.core.regs_mut();
        // SAFETY: as in `Board::ask`; `r` has eight words.
        let cycles = unsafe {
            let m = &*self.board.machine;
            (m.call)(m.who, pc, r.r.as_mut_ptr())
        };
        if cycles <= 0 {
            return false;
        }
        r.pc = r.rets;
        // The counter only, as when the machine writes the registers back.
        self.core.interp_mut().advance_idle(cycles as u64);
        self.board.elapse(cycles as u64);
        true
    }

    /// The run of `self.board.turns`, and what follows it.
    fn run_turns(&mut self) -> Exit {
        loop {
            self.board.from = self.board.now();
            // SAFETY: as in `Board::ask`.
            unsafe { (*self.board.machine).from = self.board.from };
            let mut t = self.board.lend();
            let budget = Budget::cycles(t.end).with_overrun(OVERRUN);
            let (_, exit) = self.core.run_turns(&mut self.board, budget, &mut t);
            self.board.took(&t);
            match exit {
                Exit::Breakpoint(pc) if self.called(pc) => {}
                _ => return exit,
            }
            let now = self.board.now();
            if now < self.board.turns.end {
                continue;
            }
            // The next turn, if there is one, begins here.
            let step = self.board.turns.step;
            if step != 0 && now + step < self.board.turns.limit && !self.board.turns_over() {
                self.board.turns.last = now;
                self.board.turns.end = now + step;
            } else if !self.board.next(self.core.regs().pc) {
                return Exit::Budget;
            }
        }
    }

    /// The same without turns, and with a call at each of the `entries`.
    fn run(&mut self, cycles: u64) -> Exit {
        let end = self.board.now().saturating_add(cycles.max(1));
        loop {
            let left = end.saturating_sub(self.board.now()).max(1);
            let budget = Budget::cycles(left).with_overrun(OVERRUN);
            let (_, exit) = self.core.run(&mut self.board, budget);
            let Exit::Breakpoint(pc) = exit else {
                return exit;
            };
            if self.called(pc) {
                if self.board.now() >= end {
                    return Exit::Budget;
                }
                continue;
            }
            let Some(enter) = self.enter else {
                return exit;
            };
            if self.stop_at == Some(pc) || self.entries.binary_search(&pc).is_err() {
                return exit;
            }
            // SAFETY: as in `Board::ask`.
            let who = unsafe { (*self.board.machine).who };
            enter(who, pc, self.core.regs().r.as_ptr());
            let (_, exit) = self.core.step_past_trap(&mut self.board);
            let over = self.board.now() >= end || self.board.yield_requested();
            match exit {
                Exit::Budget if !over => {}
                Exit::Breakpoint(pc) if self.stop_at != Some(pc) && !over => {}
                Exit::Breakpoint(pc) if self.stop_at != Some(pc) => return Exit::Budget,
                _ => return exit,
            }
        }
    }
}

/// # Safety
/// `machine` and the memory of the `n` windows at `windows` live as long as the core, and all
/// windows have the same distance between the guest's and the host's address.
#[no_mangle]
pub unsafe extern "C" fn fast_new(
    machine: *mut Machine,
    windows: *const Window,
    n: i32,
    timed: i32,
    trap: u32,
    trap_size: u32,
) -> *mut Fast {
    let mut core = Translator::new();
    if timed != 0 {
        core.keep_timing_model(TimingConfig::new());
    }
    core.set_strict(Strict {
        self_nest: true,
        imask_unmaskable: true,
    });
    core.set_traps(
        TrapSlot::Rom,
        Traps::range(trap, trap.wrapping_add(trap_size)),
    );
    core.reset(0);
    let mut f = Box::new(Fast {
        core,
        board: Board {
            machine,
            windows: std::slice::from_raw_parts(windows, n as usize).to_vec(),
            exceptions: std::ptr::null(),
            exceptions_before: Rc::default(),
            turns: FastTurns::default(),
            from: 0,
            first: 0,
        },
        stop_at: None,
        entries: Vec::new(),
        enter: None,
    });
    // The same as `Fast::called`, for a call out of translated code, which goes on after it.
    let (exceptions, before) = (
        f.core.interp().exceptions_word(),
        f.board.exceptions_before.clone(),
    );
    f.board.exceptions = exceptions;
    f.core.set_trap_service(Some(Box::new(move |r, _| {
        if exceptions.read() != before.get() {
            return ServiceOutcome::NotServed;
        }
        let cycles = ((*machine).call)((*machine).who, r.pc, r.r.as_mut_ptr());
        if cycles <= 0 {
            return ServiceOutcome::NotServed;
        }
        r.pc = r.rets;
        ServiceOutcome::Took(cycles as u64)
    })));
    Box::into_raw(f)
}

/// # Safety
/// As every function below: `f` is from `fast_new`, not freed, and not running.
#[no_mangle]
pub unsafe extern "C" fn fast_free(f: *mut Fast) {
    drop(Box::from_raw(f));
}

/// # Safety
/// See `fast_free`.
#[no_mangle]
pub unsafe extern "C" fn fast_reset(f: *mut Fast) {
    (*f).core.reset(0);
}

/// # Safety
/// See `fast_free`; `turns` and `stop` can be written.
#[no_mangle]
pub unsafe extern "C" fn fast_run(f: *mut Fast, turns: *mut FastTurns, stop: *mut Stop) -> End {
    let f = &mut *f;
    (*f.board.machine).stop = 0;
    (*f.board.machine).over = 0;
    f.board.exceptions_before.set(f.core.interp().exceptions());
    f.board.turns = *turns;
    let exit = match f.enter {
        None => f.run_turns(),
        Some(_) => f.run((*turns).end.saturating_sub(f.board.now())),
    };
    *turns = f.board.turns;
    let last = f.core.last_exception();
    let mut pc = f.core.regs().pc;
    let end = match exit {
        Exit::Budget => End::Time,
        Exit::Idle => End::Idle,
        Exit::Breakpoint(at) => {
            pc = at;
            End::Trap
        }
        Exit::Fault(e) => {
            pc = e.pc;
            End::Exception
        }
        Exit::Halt(HaltReason::DoubleFault) => {
            pc = last.map_or(pc, |e| e.pc);
            End::DoubleFault
        }
        Exit::Halt(_) => End::Emulation,
    };
    *stop = Stop {
        pc,
        cause: last.map_or(0, |e| u32::from(e.cause.code())),
        address: last.and_then(|e| e.addr).unwrap_or(0),
        raised: f.core.interp().exceptions(),
    };
    end
}

/// # Safety
/// See `fast_free`.
#[no_mangle]
pub unsafe extern "C" fn fast_advance(f: *mut Fast, cycles: u64) {
    (*f).core.advance_idle(cycles);
}

/// # Safety
/// See `fast_free`.
#[no_mangle]
pub unsafe extern "C" fn fast_wake(f: *mut Fast) {
    (*f).core.interp_mut().wake();
}

/// # Safety
/// See `fast_free`.
#[no_mangle]
pub unsafe extern "C" fn fast_go_on(f: *mut Fast) {
    (*f).core.interp_mut().clear_stop();
}

/// # Safety
/// See `fast_free`; `to` can be written.
#[no_mangle]
pub unsafe extern "C" fn fast_get(f: *const Fast, to: *mut FastRegs) {
    let r: &Regs = (*f).core.regs();
    let acc = |a: u64| Acc {
        w: a as u32,
        x: (a >> 32) as u32 & 0xff,
    };
    let hw_loop = |n: usize| Loop {
        count: r.lc[n],
        top: r.lt[n],
        bottom: r.lb[n],
    };
    *to = FastRegs {
        r: r.r,
        p: r.p,
        sp: r.sp,
        fp: r.fp,
        i: r.i,
        m: r.m,
        b: r.b,
        l: r.l,
        a: [acc(r.a0), acc(r.a1)],
        loops: [hw_loop(0), hw_loop(1)],
        usp: r.usp,
        seqstat: r.seqstat,
        syscfg: r.syscfg,
        rets: r.rets,
        reti: r.reti,
        retx: r.retx,
        retn: r.retn,
        rete: r.rete,
        cycles: [r.cycles, r.cycles2],
        astat: r.astat,
        pc: r.pc,
    };
}

/// # Safety
/// See `fast_free`; `from` can be read.
#[no_mangle]
pub unsafe extern "C" fn fast_set(f: *mut Fast, from: *const FastRegs) {
    let from = &*from;
    let r = (*f).core.regs_mut();
    let acc = |n: usize| u64::from(from.a[n].x & 0xff) << 32 | u64::from(from.a[n].w);
    let [one, two] = &from.loops;
    *r = Regs {
        r: from.r,
        p: from.p,
        sp: from.sp,
        fp: from.fp,
        usp: from.usp,
        i: from.i,
        m: from.m,
        l: from.l,
        b: from.b,
        a0: acc(0),
        a1: acc(1),
        astat: from.astat,
        lc: [one.count, two.count],
        lt: [one.top, two.top],
        lb: [one.bottom, two.bottom],
        rets: from.rets,
        reti: from.reti,
        retx: from.retx,
        retn: from.retn,
        rete: from.rete,
        seqstat: from.seqstat,
        syscfg: from.syscfg,
        cycles: from.cycles[0],
        cycles2: from.cycles[1],
        ipend: r.ipend,
        ilat: r.ilat,
        imask: r.imask,
        pc: from.pc,
    };
}

/// # Safety
/// See `fast_free`; `value` can be written.
#[no_mangle]
pub unsafe extern "C" fn fast_core_read(f: *const Fast, addr: u32, value: *mut u32) -> i32 {
    match (*f).core.interp().core_register(addr) {
        Some(v) => {
            *value = v;
            1
        }
        None => 0,
    }
}

/// # Safety
/// See `fast_free`.
#[no_mangle]
pub unsafe extern "C" fn fast_core_write(f: *mut Fast, addr: u32, value: u32) -> i32 {
    i32::from((*f).core.interp_mut().set_core_register(addr, value))
}

/// # Safety
/// See `fast_free`.
#[no_mangle]
pub unsafe extern "C" fn fast_written(f: *mut Fast, addr: u32, size: u32) {
    (*f).core.invalidate(addr, addr.saturating_add(size));
}

/// # Safety
/// See `fast_free`.
#[no_mangle]
pub unsafe extern "C" fn fast_code_pages(f: *const Fast) -> *const u64 {
    (*f).core.code_page_bits()
}

/// # Safety
/// See `fast_free`.
#[no_mangle]
pub unsafe extern "C" fn fast_stop_at(f: *mut Fast, pc: u32) {
    (*f).stop_at = (pc & 1 == 0).then_some(pc);
    (*f).arm();
}

/// # Safety
/// See `fast_free`; `pcs` has `n` words.
#[no_mangle]
pub unsafe extern "C" fn fast_entries(
    f: *mut Fast,
    pcs: *const u32,
    n: i32,
    enter: Option<EnterFn>,
) {
    (*f).entries = match n {
        0 => Vec::new(),
        n => std::slice::from_raw_parts(pcs, n as usize).to_vec(),
    };
    (*f).entries.sort_unstable();
    (*f).entries.dedup();
    (*f).enter = enter;
    (*f).arm();
}

/// # Safety
/// See `fast_free`.
#[no_mangle]
pub unsafe extern "C" fn fast_watch(f: *mut Fast, step: Option<StepFn>, wrote: Option<WroteFn>) {
    let who = (*(*f).board.machine).who;
    let mut hooks = Hooks::none();
    if let Some(call) = step {
        hooks.step = Some(Box::new(move |r: &Regs, since| {
            let mut seen = [0; 10];
            seen[..8].copy_from_slice(&r.r);
            seen[8] = r.sp;
            seen[9] = r.rets;
            call(who, r.pc, seen.as_ptr(), since)
        }));
    }
    if let Some(call) = wrote {
        hooks.mem = Some(Box::new(move |a: &MemAccess| {
            if a.kind == AccessKind::Store {
                call(who, a.addr, i32::from(a.width.bytes()));
            }
        }));
    }
    (*f).core.set_hooks(hooks);
}

/// # Safety
/// See `fast_free`.
#[no_mangle]
pub unsafe extern "C" fn fast_instructions(f: *const Fast) -> u64 {
    (*f).core.instructions()
}

/// # Safety
/// See `fast_free`.
#[no_mangle]
pub unsafe extern "C" fn fast_print_stats(f: *const Fast) {
    let core = &(*f).core;
    eprintln!("{:#?}\n{:#?}", core.stats, core.pin_stats());
}

/// # Safety
/// See `fast_free`.
#[no_mangle]
pub unsafe extern "C" fn fast_turn_end(f: *const Fast) -> *const u64 {
    (*f).core.turn_end_word()
}

/// # Safety
/// See `fast_free`; what comes back is good as long as the core lives.
#[no_mangle]
pub unsafe extern "C" fn fast_pc(f: *const Fast) -> *const u32 {
    (*f).core.interp().access_pc()
}
