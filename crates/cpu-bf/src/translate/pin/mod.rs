//! The pinned-register tier (`docs/translator.md`, "The pinned-register tier"), AArch64 macOS on
//! Apple silicon only, on by default since 2026-11-30 (`EMU_XY_PIN=0` or
//! [`super::Translator::set_pinned`] turns it off): a direct AArch64 emitter over the translator's
//! `Plan`s with the guest register file in fixed host registers in all of its code.
//!
//! **The register assignment** (`emit.rs`, `RMAP`): R0-R7 in x19-x26, P0 and P1 in x27 and x28,
//! P2-P5 in x9-x12, SP in x13, FP in x14; the `Regs` pointer in x15, the RAM arena base in x5,
//! the page-flag map in x6, the budget counter in x7 and the ASTAT word in x8. AZ, AN, AC0 and
//! V (with their copies) live in the host NZCV (Z, N, C, V); their bits in x8 are stale while
//! translated code runs and the exit thunk writes them back. Scratch: x0-x4, x30, x16, x17. x18 and
//! x29 are never written by translated code; the host stack holds the frame of [`Frame`].
//!
//! **The two forms**. The fast form charges a block's length at its entry (`sub`,
//! `tbnz` on the sign of x7, which holds the soft budget left less one) and tests the sign at
//! a stop point; the hard limit is checked in the entry's cold path. The precise form counts
//! every instruction against the hard budget (x7 the hard budget left) and always leaves for
//! the dispatcher at the block's end: it runs budget tails. Every block start is in the same
//! state, so a static successor is one direct branch (patched when the successor is compiled,
//! unpatched when it is dropped) and a dynamic one probes this tier's own table.
//!
//! **Leaving** is one shared thunk: it stores the pinned registers and ASTAT to `Regs`, the pc,
//! the budget to `ctx.budget`, restores the host's callee-saved registers and returns the
//! dispatcher's exit code (its tail alone, `thunk_mem`, when `Regs` hold the state already).
//! CYCLES is derived: the dispatcher adds the executed count after the call, as translated code
//! leaves CYCLES at `cycles_at_entry + CCEN x executed`.
//!
//! **Call-outs**. An instruction the emitter does not
//! compile, and a compiled one whose access the map does not certify (an MMR, a page not yet
//! filled, a store into code) or whose dynamic target is odd, runs through the call-out thunk:
//! the pinned state goes to `Regs`, [`p_insn`] runs the instruction on the interpreter and
//! decides as the Cranelift tier's code would whether the block goes on, and the state comes
//! back. Every probe of an instruction comes before any of its effects, so a miss can hand the
//! whole instruction over. The `func_entry` hook of a `CALL` is [`p_entry`].

pub mod asm;
pub mod emit;

use std::collections::HashMap;
use std::mem::offset_of;

use cpu_api::{HaltReason, Regs};

use self::asm::{Asm, Mem, Sh, SP, ZR};
use super::ctx::{
    Ctx, Decoded, EXIT_EVENT, EXIT_EXC, EXIT_HALT, EXIT_IDLE, ST_BRANCH, ST_EXC, ST_EXIT, ST_HALT,
    ST_IDLE, ST_MMR, ST_OK,
};
use super::plan::{AddrPlan, Loc, Opnd, Plan};
use crate::interp::{Ctl, Interp};

pub use super::pinstats::PinStats;

/// Nothing was executed and the dispatcher must run the block's Cranelift function (an ASTAT
/// the tier cannot hold at the trampoline: AC0 ≠ AC0_COPY or V ≠ V_COPY).
pub const EXIT_DECLINE: i64 = 100;

/// Entry modes of the trampoline.
pub const MODE_FAST: u64 = 0;
pub const MODE_PRECISE: u64 = 1;

/// Table entries (the pinned code's own, keyed like the translator's).
pub const TABLE_BITS: u32 = 14;
pub const TABLE_MASK: u32 = (1 << TABLE_BITS) - 1;

/// A call-out's result ([`p_insn`]): 0 continues after the instruction; with this bit the
/// pinned code leaves through [`PinTier`]'s memory-state thunk with the exit code in the low
/// byte, the registers, `regs.pc` and `ctx.stop` already as the exit needs them.
pub const PL_LEAVE: u64 = 1 << 16;
/// With [`PL_LEAVE`]: the instruction completed (else nothing of it counts: an exception).
pub const PL_AFTER: u64 = 1 << 8;
/// The `idx` argument of [`p_insn`]: the call-out is a map miss of a compiled instruction
/// (diagnostics).
pub const PI_MISS: u64 = 1 << 32;
/// The shift of the `idx` argument's count of the instruction's first accesses that pinned
/// code has priced already (`emit::E::exit_priced`): the interpreter makes them at no cost.
pub const PI_PRICED: u32 = 33;

/// The host stack frame the trampoline builds (byte offsets from the host SP).
pub struct Frame;
impl Frame {
    /// x29, x30, then x19-x28.
    pub const SAVE: i32 = 0;
    pub const CTX: u32 = 96;
    /// `ctx.over + 1`.
    pub const OVER1: u32 = 104;
    /// Added to x7 to give `ctx.budget`: `over + 1` (fast) or 0 (precise).
    pub const BADJ: u32 = 112;
    pub const TABLE: u32 = 120;
    /// The call-out thunk's return address.
    pub const RET: u32 = 128;
    /// `ctx.ltab`: the timed translator's recent-line table ([`PinTier::line_stub`]).
    pub const LTAB: u32 = 136;
    /// x0-x3 across [`PinTier::line_stub`].
    pub const LINE: i32 = 144;
    pub const SIZE: i32 = 176;
}

/// A table entry: the guest pc (1, odd, when empty) and the fast entry.
#[repr(C)]
pub struct Entry {
    pub pc: u32,
    pub _pad: u32,
    pub func: u64,
}

/// What the tier compiles from: one block as the translator discovered and planned it.
pub struct BlockIn<'a> {
    /// The translator's block id (the call-outs find the block's decode by it).
    pub id: u32,
    pub start: u32,
    pub insns: &'a [Decoded],
    pub plans: &'a [Plan],
    /// Ends at a known loop bottom.
    pub bottom: bool,
    /// Static successors may be linked and dynamic ones looked up in the table (a supervisor
    /// block: `precompile::Shape::chain` and `table`); else every block end leaves.
    pub chain: bool,
    pub table: bool,
    /// The `func_entry` hook is installed: a `CALL` reports its target ([`p_entry`]).
    pub func_entry: bool,
    /// The flat-memory mode (oracle fixtures): CYCLES does not count.
    pub flat: bool,
    /// Self-nesting is modelled: a latched interrupt of the level in service counts as pending
    /// in the inline test, and the dispatcher decides with SYSCFG.SNEN.
    pub self_nest: bool,
    /// The last instruction's static successor when the `Rom` trap slot holds it (a call of a
    /// ROM routine): the fast form serves it in the run ([`p_rom`]) instead of leaving.
    pub rom: Option<u32>,
    /// The routine there, if it only computes (`Cpu::set_pure_services`).
    pub pure: Option<cpu_api::PureService>,
    /// The timed translator's costs for the block (`translate::timed`): the budget counts
    /// cycles and instructions together; `None` one per instruction.
    pub charge: Option<&'a crate::timing::Timeline>,
    /// The timed translator's fetch check (`timed::FetchCheck`).
    pub fetch: Option<&'a super::timed::FetchCheck>,
}

/// One compiled block.
struct Compiled {
    start: u32,
    fast: u64,
    /// The precise form's entry, 0 until a budget tail first needs it ([`PinTier::entry`]).
    precise: u64,
    /// What the precise form is compiled from besides the decode and the plans: `BlockIn`'s
    /// flags as they were for the fast form.
    shape: (bool, bool, bool, bool, bool, bool, Option<u32>),
    /// The timed translator's costs the fast form was compiled with (for the precise form).
    charge: Option<crate::timing::Timeline>,
    /// Branch sites in this block's code aimed at another block's entry, with the stub each
    /// returns to when unlinked: (site address, target pc, stub address).
    sites: Vec<(u64, u32, u64)>,
    /// The fast form's static count (`emit::Out::counts`) and whether it has a specialised
    /// loop.
    pub counts: [[usize; 8]; 2],
    pub spec: bool,
    /// The plans the block was compiled from ([`p_insn`]'s map fills read the addresses).
    plans: Vec<Plan>,
    /// In the table and linkable (a supervisor block).
    linked: bool,
    /// The fast form's data estimates are not all the recent-line table's (`emit::Out`).
    est_fixed: bool,
}

pub struct PinTier {
    code: code::Code,
    trampoline: u64,
    thunk: u64,
    thunk_mem: u64,
    callout: u64,
    leaf: u64,
    pure: u64,
    turn: u64,
    turn_hard: u64,
    line: [u64; LINE_STUBS],
    miss: u64,
    table: Box<[Entry]>,
    /// By translator block id.
    blocks: Vec<Option<Compiled>>,
    /// Fast entries by start pc (supervisor full blocks).
    by_pc: HashMap<u32, u32>,
    /// Link sites waiting for (or linked to) a target pc: (owner id, site, stub).
    sites_to: HashMap<u32, Vec<(u32, u64, u64)>>,
    pub stats: PinStats,
    /// The timing harness's mode (`Translator::bench_self_link`): the block starting here
    /// has every static successor linked to itself (benchmarks only; never set in a run).
    pub self_link: Option<u32>,
    /// Tests only (`Translator::set_pin_callouts`): every instruction but a block's ending
    /// transfer is compiled as a call-out.
    pub callouts_only: bool,
    /// `EMU_XY_PIN_HIST`: call-outs by kind (diagnostics), printed when the tier is dropped.
    pub hist: Option<HashMap<String, u64>>,
    /// `EMU_XY_PIN_PRECISE=eager` (measuring the layout): each block's precise form
    /// is emitted with its fast form, after it in the hot region, instead of at its first budget
    /// tail.
    precise_eager: bool,
}

/// The addresses of the shared stubs a block's code branches to.
#[derive(Clone, Copy)]
pub struct Stubs {
    /// The exit thunk: pc in w0, exit code in x1; stores the pinned state.
    pub thunk: u64,
    /// The exit thunk's tail: exit code in x1; `Regs` already hold the state.
    pub thunk_mem: u64,
    /// The call-out thunk: the Rust function in x16, its arguments after `ctx` in x0-x3.
    pub callout: u64,
    /// [`p_insn`] and [`p_entry`].
    pub p_insn: u64,
    pub p_entry: u64,
    /// [`p_mac`] (every `Dreg = Dreg * Dreg` mode is compiled).
    pub p_mac: u64,
    /// [`p_rom`] (through `callout`) and [`p_mem`] (through `leaf`).
    pub p_rom: u64,
    pub p_mem: u64,
    /// [`p_sys`] (through `leaf`).
    pub p_sys: u64,
    /// The leaf call-out thunk: the Rust function in x16, its arguments after `ctx` in x0-x2; for a
    /// function that reads and writes none of the pinned state ([`p_entry`], [`p_mem`]). It keeps
    /// the caller-saved pinned registers, NZCV and x30 on the host stack around the call.
    pub leaf: u64,
    /// The same for a `PureService` in x16, its arguments and results in x0 and x1.
    pub pure: u64,
    /// [`PinTier::callouts_only`].
    pub callouts_only: bool,
    /// The next turn's start ([`PinTier::turn_stub`]), and the same where the running one is at
    /// its hard budget.
    pub turn: u64,
    pub turn_hard: u64,
    /// The line map's cold paths ([`PinTier::line_stub`]), by [`line_stub_index`].
    pub line: [u64; LINE_STUBS],
}

/// The cold paths of an access under the timed translator's estimate: by width, load or store,
/// and whether the site charges the miss price without the table (`emit::Out::est_fixed`).
pub const LINE_STUBS: usize = 12;
pub fn line_stub_index(width: u32, write: bool, fixed: bool) -> usize {
    width.trailing_zeros() as usize + 3 * usize::from(write) + 6 * usize::from(fixed)
}

impl PinTier {
    pub fn new() -> Option<PinTier> {
        let mut code = code::Code::new(256 << 20)?;
        let (tramp, thunk, mem_at, callout) = Self::stubs();
        let (leaf, pure) = (Self::leaf_stub(true), Self::leaf_stub(false));
        let lines: Vec<Vec<u32>> = (0..LINE_STUBS)
            .map(|k| Self::line_stub(1 << (k % 3), k / 3 % 2 == 1, k >= 6))
            .collect();
        let (turn, hard) = Self::turn_stub();
        let total = tramp.len()
            + turn.len()
            + thunk.len()
            + callout.len()
            + leaf.len()
            + pure.len()
            + 2
            + lines.iter().map(Vec::len).sum::<usize>();
        let base = code.reserve(total)?;
        let trampoline = base;
        let thunk_at = base + 4 * tramp.len() as u64;
        let callout_at = thunk_at + 4 * thunk.len() as u64;
        let leaf_at = callout_at + 4 * callout.len() as u64;
        // The table's empty entries' code: leave with `EXIT_OK` at the target in w0 (any pc
        // may be a dynamic target, so an entry's pc alone cannot mark it empty).
        let miss = leaf_at + 4 * leaf.len() as u64;
        let mut all = tramp;
        all.extend(thunk);
        all.extend(callout);
        all.extend(leaf);
        all.push(0xd280_0001); // movz x1, #0
        all.push(Asm::branch_word(miss + 4, thunk_at)?);
        let mut line = [0; LINE_STUBS];
        for (at, s) in line.iter_mut().zip(lines) {
            *at = base + 4 * all.len() as u64;
            all.extend(s);
        }
        let turn_at = base + 4 * all.len() as u64;
        all.extend(turn);
        let pure_at = base + 4 * all.len() as u64;
        all.extend(pure);
        code.write(base, &all);
        let table = (0..1usize << TABLE_BITS)
            .map(|_| Entry {
                pc: 1,
                _pad: 0,
                func: miss,
            })
            .collect();
        Some(PinTier {
            code,
            trampoline,
            thunk: thunk_at,
            thunk_mem: thunk_at + 4 * mem_at as u64,
            callout: callout_at,
            leaf: leaf_at,
            pure: pure_at,
            turn: turn_at + 4 * hard as u64,
            turn_hard: turn_at,
            line,
            miss,
            table,
            blocks: Vec::new(),
            by_pc: HashMap::new(),
            sites_to: HashMap::new(),
            stats: PinStats::default(),
            self_link: None,
            callouts_only: false,
            hist: std::env::var_os("EMU_XY_PIN_HIST").map(|_| HashMap::new()),
            precise_eager: std::env::var("EMU_XY_PIN_PRECISE").is_ok_and(|v| v == "eager"),
        })
    }

    fn stubs_of(&self) -> Stubs {
        Stubs {
            thunk: self.thunk,
            thunk_mem: self.thunk_mem,
            callout: self.callout,
            p_insn: p_insn as *const () as u64,
            p_entry: p_entry as *const () as u64,
            p_mac: p_mac as *const () as u64,
            p_rom: p_rom as *const () as u64,
            p_mem: p_mem as *const () as u64,
            p_sys: p_sys as *const () as u64,
            leaf: self.leaf,
            pure: self.pure,
            turn: self.turn,
            turn_hard: self.turn_hard,
            line: self.line,
            callouts_only: self.callouts_only,
        }
    }

    /// Load (or store) the 16 pinned registers from (to) `Regs`: a pair where two are
    /// adjacent there (R0-R7, P0-P5, SP and FP are), else one at a time.
    fn pinned_io(a: &mut Asm, load: bool) {
        use emit::{reg_off, REGS, RMAP};
        let mut k = 0;
        while k < RMAP.len() {
            let o = reg_off(k);
            if k + 1 < RMAP.len() && reg_off(k + 1) == o + 4 && o < 252 {
                a.pair_w(load, RMAP[k], RMAP[k + 1], REGS, o as i32);
                k += 2;
            } else {
                let m = if load { Mem::LdrW } else { Mem::StrW };
                a.mem_imm(m, RMAP[k], REGS, o);
                k += 1;
            }
        }
    }

    /// The ASTAT word from x8 and NZCV into `Regs`, with `t0` and `t1` as temporaries.
    fn store_astat(a: &mut Asm, t0: u32, t1: u32) {
        use emit::{AST, REGS};
        a.mrs_nzcv(t0);
        // Clear AZ AN AC0_COPY V_COPY AC0 V, then insert them from NZCV.
        a.mov_imm_w(t1, !(0x0100_100f_u32));
        a.and(false, AST, AST, t1);
        for (from, to) in [
            (31u32, &[1u32][..]),
            (30, &[0]),
            (29, &[12, 2]),
            (28, &[24, 3]),
        ] {
            a.ubfx(true, t1, t0, from, 1);
            for &b in to {
                a.bfi(false, AST, t1, b, 1);
            }
        }
        a.mem_imm(Mem::StrW, AST, REGS, offset_of!(Regs, astat) as u32);
    }

    /// NZCV from AN, AZ, AC0, V of x8, with `t0` and `t1` as temporaries.
    fn load_nzcv(a: &mut Asm, t0: u32, t1: u32) {
        use emit::AST;
        // AN (bit 1) and AZ (bit 0) to N and Z by one shift; AC0 and V by a field each.
        a.lsl_imm(false, t1, AST, 30);
        for (bit, at) in [(12u32, 29u32), (24, 28)] {
            a.ubfx(false, t0, AST, bit, 1);
            a.bfi(false, t1, t0, at, 1);
        }
        a.msr_nzcv(t1);
    }

    /// The entry trampoline (C ABI: `ctx` x0, `regs` x1, entry x2, mode x3, table x4), the
    /// exit thunk (pc in w0, exit code in x1; its memory-state tail at the returned word
    /// offset) and the call-out thunk.
    #[allow(clippy::type_complexity)]
    fn stubs() -> (Vec<u32>, Vec<u32>, usize, Vec<u32>) {
        use emit::{ARENA, AST, BUD, MAP, REGS};
        let r = |o: usize| o as u32;
        let mut a = Asm::new();
        // Frame and callee-saved registers.
        a.pair(false, 29, 30, SP, -Frame::SIZE, true, false);
        for (k, p) in [(19, 20), (21, 22), (23, 24), (25, 26), (27, 28)]
            .iter()
            .enumerate()
        {
            a.pair(false, p.0, p.1, SP, 16 + 16 * k as i32, false, false);
        }
        a.add_imm(true, 29, SP, 0);
        a.mem_imm(Mem::StrX, 0, SP, Frame::CTX);
        a.mem_imm(Mem::StrX, 4, SP, Frame::TABLE);
        a.mem_imm(Mem::LdrX, 16, 0, r(offset_of!(Ctx, ltab)));
        a.mem_imm(Mem::StrX, 16, SP, Frame::LTAB);
        a.mem_imm(Mem::LdrX, 16, 0, r(offset_of!(Ctx, over)));
        a.add_imm(true, 16, 16, 1);
        a.mem_imm(Mem::StrX, 16, SP, Frame::OVER1);
        a.mem_imm(Mem::LdrX, BUD, 0, r(offset_of!(Ctx, budget)));
        let precise = a.label();
        let common = a.label();
        a.cb(true, true, 3, precise);
        a.mem_imm(Mem::StrX, 16, SP, Frame::BADJ);
        a.sub(true, BUD, BUD, 16);
        a.b(common);
        a.bind(precise);
        a.mem_imm(Mem::StrX, ZR, SP, Frame::BADJ);
        a.bind(common);
        a.mov_x(REGS, 1);
        a.mem_imm(Mem::LdrX, ARENA, 0, r(offset_of!(Ctx, arena)));
        a.mem_imm(Mem::LdrX, MAP, 0, r(offset_of!(Ctx, pin_map)));
        a.mov_x(16, 2);
        Self::pinned_io(&mut a, true);
        a.mem_imm(Mem::LdrW, AST, REGS, r(offset_of!(Regs, astat)));
        // AC0 == AC0_COPY and V == V_COPY, or decline: every compiled setter writes a flag and
        // its copy together, so NZCV can hold both.
        let decline = a.label();
        a.ubfx(false, 0, AST, 12, 1);
        a.ubfx(false, 1, AST, 2, 1);
        a.sub(false, 0, 0, 1);
        a.cb(true, false, 0, decline);
        a.ubfx(false, 0, AST, 24, 1);
        a.ubfx(false, 1, AST, 3, 1);
        a.sub(false, 0, 0, 1);
        a.cb(true, false, 0, decline);
        Self::load_nzcv(&mut a, 0, 1);
        a.br(16);
        a.bind(decline);
        a.mov_imm_x(0, EXIT_DECLINE as u64);
        Self::epilogue(&mut a);
        let (tramp, _) = a.finish().expect("trampoline");

        // The exit thunk; its tail (from `mem`) for an exit whose state is in `Regs` already.
        let mut t = Asm::new();
        t.mem_imm(Mem::StrW, 0, REGS, r(offset_of!(Regs, pc)));
        Self::pinned_io(&mut t, false);
        Self::store_astat(&mut t, 2, 3);
        let mem = t.label();
        t.bind(mem);
        t.mem_imm(Mem::LdrX, 0, SP, Frame::CTX);
        t.mem_imm(Mem::LdrX, 3, SP, Frame::BADJ);
        t.add(true, 3, BUD, 3);
        t.mem_imm(Mem::StrX, 3, 0, r(offset_of!(Ctx, budget)));
        t.mov_x(0, 1);
        Self::epilogue(&mut t);
        let (thunk, labels) = t.finish().expect("thunk");
        let mem_at = labels[mem.0].expect("bound");

        // The call-out thunk (`bl` from pinned code): the Rust function in x16, its arguments
        // after `ctx` in x0-x3; x7 is the budget before the calling instruction (`ctx.budget`
        // less BADJ). The pinned state goes to `Regs` and `ctx.budget`, the function runs,
        // and the state comes back from them (the function may have changed any of it; it
        // returns with AC0 == AC0_COPY and V == V_COPY, or asks to leave). x0 is its result.
        let mut c = Asm::new();
        c.mem_imm(Mem::StrX, 30, SP, Frame::RET);
        Self::pinned_io(&mut c, false);
        // x9 and x10 hold P2 and P3, stored above: free until the reload.
        Self::store_astat(&mut c, 9, 10);
        c.mem_imm(Mem::LdrX, 9, SP, Frame::CTX);
        c.mem_imm(Mem::LdrX, 10, SP, Frame::BADJ);
        c.add(true, 10, BUD, 10);
        c.mem_imm(Mem::StrX, 10, 9, r(offset_of!(Ctx, budget)));
        c.mov_x(4, 3);
        c.mov_x(3, 2);
        c.mov_x(2, 1);
        c.mov_x(1, 0);
        c.mov_x(0, 9);
        c.blr(16);
        c.mem_imm(Mem::LdrX, 9, SP, Frame::CTX);
        c.mem_imm(Mem::LdrX, REGS, 9, r(offset_of!(Ctx, regs)));
        c.mem_imm(Mem::LdrX, ARENA, 9, r(offset_of!(Ctx, arena)));
        c.mem_imm(Mem::LdrX, MAP, 9, r(offset_of!(Ctx, pin_map)));
        c.mem_imm(Mem::LdrX, BUD, 9, r(offset_of!(Ctx, budget)));
        c.mem_imm(Mem::LdrX, 10, SP, Frame::BADJ);
        c.sub(true, BUD, BUD, 10);
        Self::pinned_io(&mut c, true);
        c.mem_imm(Mem::LdrW, AST, REGS, r(offset_of!(Regs, astat)));
        Self::load_nzcv(&mut c, 16, 17);
        c.mem_imm(Mem::LdrX, 30, SP, Frame::RET);
        c.ret();
        let (callout, _) = c.finish().expect("callout");
        (tramp, thunk, mem_at, callout)
    }

    /// The leaf call-out thunk (`bl` from pinned code): the Rust function in x16, with `ctx` its
    /// arguments after `ctx` in x0-x2 (and `p_mem`'s last in x4), else its arguments as they are. The
    /// function touches no pinned state, so only what the C ABI lets it clobber is kept: x5-x15
    /// (the arena, map, budget, ASTAT, P2-P5, SP, FP and `Regs` registers), NZCV and the return
    /// address, below the frame.
    fn leaf_stub(ctx: bool) -> Vec<u32> {
        const LEAF: i32 = 112;
        let mut l = Asm::new();
        l.pair(false, 30, 5, SP, -LEAF, true, false);
        for (k, p) in [(6, 7), (8, 9), (10, 11), (12, 13), (14, 15)]
            .iter()
            .enumerate()
        {
            l.pair(false, p.0, p.1, SP, 16 + 16 * k as i32, false, false);
        }
        l.mrs_nzcv(17);
        l.mem_imm(Mem::StrX, 17, SP, 96);
        if ctx {
            l.mov_x(3, 2);
            l.mov_x(2, 1);
            l.mov_x(1, 0);
            l.mem_imm(Mem::LdrX, 0, SP, LEAF as u32 + Frame::CTX);
        }
        l.blr(16);
        l.mem_imm(Mem::LdrX, 17, SP, 96);
        l.msr_nzcv(17);
        for (k, p) in [(6, 7), (8, 9), (10, 11), (12, 13), (14, 15)]
            .iter()
            .enumerate()
        {
            l.pair(true, p.0, p.1, SP, 16 + 16 * k as i32, false, false);
        }
        l.pair(true, 30, 5, SP, LEAF, false, true);
        l.ret();
        l.finish().expect("leaf").0
    }

    /// The cold path of `emit`'s `line_probe` (`bl` from pinned code): the line map's byte for the
    /// line does not allow the access, so the page map (`Ctx::map`) and, on a priced page, the
    /// recent-line table decide, the access is charged, and the line map takes the answer. The
    /// address is in w17, 0 there on return when the access may go on and 1 when it leaves
    /// before the instruction. Keeps every register but x17 and x30, and NZCV.
    fn line_stub(width: u32, write: bool, fixed: bool) -> Vec<u32> {
        use super::map;
        use emit::{BUD, MAP};
        const ADDR: u32 = 17;
        let r = |o: usize| o as u32;
        let est = r(offset_of!(Ctx, est));
        let mut a = Asm::new();
        let keep = |a: &mut Asm, load: bool| {
            a.pair(load, 0, 1, SP, Frame::LINE, false, false);
            a.pair(load, 2, 3, SP, Frame::LINE + 16, false, false);
        };
        let bit = if write { map::W } else { map::R }.trailing_zeros();
        let bit_in = if write { map::W_IN } else { map::R_IN }.trailing_zeros();
        let [part, whole, plain, done, out] = std::array::from_fn(|_| a.label());
        keep(&mut a, false);
        // The page's flags in w2.
        a.mem_imm(Mem::LdrX, 0, SP, Frame::CTX);
        a.mem_imm(Mem::LdrX, 1, 0, r(offset_of!(Ctx, map)));
        a.lsr_imm(false, 2, ADDR, map::PAGE_SHIFT);
        a.mem_reg(Mem::Ldrb, 2, 1, 2);
        a.tb(false, 2, bit, part);
        a.bind(whole);
        a.tb(false, 2, map::E.trailing_zeros(), plain);
        if fixed {
            // The miss price, the table left alone.
            a.mem_imm(Mem::LdrX, 1, 0, est + 8);
            a.sub(true, BUD, BUD, 1);
            a.b(done);
        } else {
            let [hit, none, charge] = std::array::from_fn(|_| a.label());
            let slots = crate::timing::LINES;
            a.lsr_imm(false, ADDR, ADDR, map::LINE_SHIFT);
            a.ubfx(false, 1, ADDR, 0, slots.trailing_zeros());
            a.mem_imm(Mem::LdrX, 3, SP, Frame::LTAB);
            a.addsub_sh(true, false, false, 1, 3, 1, Sh::Lsl, 2);
            a.mem_imm(Mem::LdrW, 3, 1, 0);
            a.sub(false, 3, 3, ADDR);
            a.cb(false, false, 3, hit);
            // A miss takes the slot; the line that held it leaves the line map in both modes
            // (`Lines::forget`; a line number is under 2^27, an empty slot all ones).
            a.mem_imm(Mem::LdrW, 3, 1, 0);
            a.mem_imm(Mem::StrW, ADDR, 1, 0);
            a.tb(true, 3, 31, none);
            a.mem_imm(Mem::LdrX, 1, 0, r(offset_of!(Ctx, lines)));
            a.mem_reg(Mem::Strb, ZR, 1, 3);
            a.logic_imm(true, 1, 3, 3, 1 << (32 - map::LINE_SHIFT));
            a.mem_reg(Mem::Strb, ZR, 1, 3);
            a.bind(none);
            a.mem_imm(Mem::LdrX, 1, 0, est + 8);
            a.b(charge);
            a.bind(hit);
            a.mem_imm(Mem::LdrX, 1, 0, est);
            a.bind(charge);
            a.sub(true, BUD, BUD, 1);
            // A priced page is granted whole or not at all (`Translator::map_fill`).
            a.mem_reg(Mem::Strb, 2, MAP, ADDR);
            a.b(done);
        }
        // A page outside the estimate: R and W, and in every line but its page's last also R_IN
        // and W_IN (an access starting there lies in the page).
        a.bind(plain);
        let last = a.label();
        a.logic_imm(false, 0, 1, 2, u64::from(map::R | map::W));
        a.ubfx(
            false,
            3,
            ADDR,
            map::LINE_SHIFT,
            map::PAGE_SHIFT - map::LINE_SHIFT,
        );
        a.logic_imm(
            false,
            2,
            3,
            3,
            (1 << (map::PAGE_SHIFT - map::LINE_SHIFT)) - 1,
        );
        a.cb(false, false, 3, last);
        a.ubfx(false, 3, 2, map::R_IN.trailing_zeros(), 2);
        a.orr(false, 1, 1, 3);
        a.bind(last);
        a.lsr_imm(false, ADDR, ADDR, map::LINE_SHIFT);
        a.mem_reg(Mem::Strb, 1, MAP, ADDR);
        a.bind(done);
        a.mov_w(ADDR, ZR);
        keep(&mut a, true);
        a.ret();
        // The second chance: the access wholly in its page.
        a.bind(part);
        a.tb(false, 2, bit_in, out);
        if width > 1 {
            a.ubfx(false, 1, ADDR, 0, map::PAGE_SHIFT);
            a.add_imm(false, 1, 1, width - 1);
            a.lsr_imm(false, 1, 1, map::PAGE_SHIFT);
            a.cb(true, false, 1, out);
        }
        a.b(whole);
        a.bind(out);
        a.mov_imm_w(ADDR, 1);
        keep(&mut a, true);
        a.ret();
        a.finish().expect("line stub").0
    }

    /// Where a turn ends in timed pinned code (`bl` from a stop point, or from a block's entry
    /// that no cycle of the hard budget is left for; x7 negative, the soft budget used up): begin
    /// the next turn of the run that has a cycle left (`Turns::next`, `Ctx::turns`), adding its
    /// cycles to the budget, the run's budget and the soft budget alike. x16 is 0 on return when
    /// one began, else nothing has changed and the code leaves as at the end of a single run.
    /// Clobbers x1-x3, x16, x17 and x30; keeps w0 and NZCV.
    fn turn_stub() -> (Vec<u32>, usize) {
        use super::timed::UNIT;
        use emit::BUD;
        let r = |o: usize| o as u32;
        let unit = UNIT.trailing_zeros();
        let mut a = Asm::new();
        let [none, more, fail, done, turns, noted] = std::array::from_fn(|_| a.label());
        // The entry at the hard budget: a run ahead ends there.
        a.mem_imm(Mem::LdrX, 16, SP, Frame::CTX);
        a.mem_imm(Mem::LdrX, 1, 16, r(offset_of!(Ctx, ahead)));
        a.cb(true, true, 1, none);
        let hard = 3;
        a.mem_imm(Mem::LdrX, 16, SP, Frame::CTX);
        a.mem_imm(Mem::LdrX, 1, 16, r(offset_of!(Ctx, turns)));
        a.cb(false, true, 1, none);
        a.mem_imm(Mem::LdrX, 17, 16, r(offset_of!(Ctx, turn_step)));
        // x7 = UNIT * (soft - n - 1) + the ticks and instructions: how far past the end, from 0.
        a.asr_imm(true, 2, BUD, unit);
        a.mvn_w(2, 2);
        // Turns that go on from where the last one stopped (a run ahead has such of one cycle):
        // the turns left are cycles, and none that ran late is counted.
        a.mem_imm(Mem::LdrX, 3, 16, r(offset_of!(Ctx, from_stop)));
        a.cb(false, true, 3, turns);
        a.add(true, 3, 2, 17);
        a.sub(true, 1, 1, 3);
        a.tb(true, 1, 63, none);
        a.addsub_sh(true, false, false, BUD, BUD, 3, Sh::Lsl, unit);
        a.mem_imm(Mem::StrX, 1, 16, r(offset_of!(Ctx, turns)));
        for (o, sh) in [
            (offset_of!(Ctx, turns_used), 0),
            (offset_of!(Ctx, soft), 0),
            (offset_of!(Ctx, run_budget), unit),
        ] {
            a.mem_imm(Mem::LdrX, 1, 16, r(o));
            a.addsub_sh(true, false, false, 1, 1, 3, Sh::Lsl, sh);
            a.mem_imm(Mem::StrX, 1, 16, r(o));
        }
        a.b(noted);
        a.bind(turns);
        // x3: the cycles of the turns gone by; x1: the turns left.
        a.mov_x(3, ZR);
        a.bind(more);
        a.sub_imm(true, 1, 1, 1);
        a.tb(true, 1, 63, fail);
        a.add(true, 3, 3, 17);
        a.addsub_sh(true, false, false, BUD, BUD, 17, Sh::Lsl, unit);
        a.tb(true, BUD, 63, more);
        a.mem_imm(Mem::LdrX, 17, 16, r(offset_of!(Ctx, turns)));
        a.sub(true, 17, 17, 1);
        a.mem_imm(Mem::StrX, 1, 16, r(offset_of!(Ctx, turns)));
        let late = offset_of!(Ctx, late);
        for (o, by, sh) in [
            (offset_of!(Ctx, turns_used), 17, 0),
            (offset_of!(Ctx, soft), 3, 0),
            (offset_of!(Ctx, run_budget), 3, unit),
        ] {
            a.mem_imm(Mem::LdrX, 1, 16, r(o));
            a.addsub_sh(true, false, false, 1, 1, by, Sh::Lsl, sh);
            a.mem_imm(Mem::StrX, 1, 16, r(o));
        }
        a.mem_imm(Mem::LdrX, 1, 16, r(offset_of!(Ctx, turns_begun)));
        a.add_imm(true, 1, 1, 1);
        a.mem_imm(Mem::StrX, 1, 16, r(offset_of!(Ctx, turns_begun)));
        a.cb(false, true, 2, done);
        a.mem_imm(Mem::LdrX, 1, 16, r(late));
        a.add_imm(true, 1, 1, 1);
        a.mem_imm(Mem::StrX, 1, 16, r(late));
        a.mem_imm(Mem::LdrX, 1, 16, r(late + 8));
        a.add(true, 1, 1, 2);
        a.mem_imm(Mem::StrX, 1, 16, r(late + 8));
        a.mem_imm(Mem::LdrX, 1, 16, r(late + 16));
        a.sub(true, 1, 1, 2);
        a.tb(false, 1, 63, done);
        a.mem_imm(Mem::StrX, 2, 16, r(late + 16));
        a.bind(done);
        a.bind(noted);
        a.mov_x(16, ZR);
        a.ret();
        a.bind(fail);
        a.addsub_sh(true, true, false, BUD, BUD, 3, Sh::Lsl, unit);
        a.bind(none);
        a.ret();
        (a.finish().expect("turn stub").0, hard)
    }

    fn epilogue(a: &mut Asm) {
        for (k, p) in [(19, 20), (21, 22), (23, 24), (25, 26), (27, 28)]
            .iter()
            .enumerate()
        {
            a.pair(true, p.0, p.1, SP, 16 + 16 * k as i32, false, false);
        }
        a.pair(true, 29, 30, SP, Frame::SIZE, false, true);
        a.ret();
    }

    /// Drop everything (a translator flush): the code, the table, the links.
    pub fn reset(&mut self) {
        let stats = self.stats;
        let (self_link, callouts_only) = (self.self_link, self.callouts_only);
        let hist = self.hist.take();
        if let Some(t) = PinTier::new() {
            *self = t;
        }
        self.stats = stats;
        self.self_link = self_link;
        self.callouts_only = callouts_only;
        self.hist = hist;
    }

    /// The static count of the block starting at `pc`: hot-section words by
    /// category for the generic body and the specialised loop body, and whether it has one.
    pub fn counts(&self, pc: u32) -> Option<([[usize; 8]; 2], bool)> {
        let id = *self.by_pc.get(&pc)?;
        let c = self.blocks.get(id as usize)?.as_ref()?;
        Some((c.counts, c.spec))
    }

    /// After an exit of pinned code with `code` at `pc`: an `EXIT_OK` to a block this tier
    /// holds was a dynamic target its table slot did not hold (another block took the slot):
    /// put the block back, as the dispatcher's `table_restore` does for the Cranelift tier's.
    /// Not state.
    pub fn note_exit(&mut self, code: i64, pc: u32) {
        self.stats.exits[(code as usize).min(7)] += 1;
        if code == 0 {
            if let Some(f) = self.by_pc.get(&pc).and_then(|&id| self.fast(id)) {
                self.stats.ok_to_pinned += 1;
                let slot = ((pc >> 1) & TABLE_MASK) as usize;
                self.table[slot] = Entry {
                    pc,
                    _pad: 0,
                    func: f,
                };
            }
        }
    }

    /// Whether a block starting at `pc` is compiled in this tier.
    pub fn has_pc(&self, pc: u32) -> bool {
        self.by_pc.contains_key(&pc)
    }

    pub fn has(&self, id: u32) -> bool {
        self.blocks.get(id as usize).is_some_and(|b| b.is_some())
    }

    /// Whether block `id` is compiled here with every data estimate through the recent-line
    /// table, as the interpreter's (`TimingModel::estimate`): a dispatch of it costs what the
    /// block run on the interpreter (tier 0) costs (the wait-loop witness under timing).
    pub fn estimates_exact(&self, id: u32) -> bool {
        self.blocks
            .get(id as usize)
            .and_then(|b| b.as_ref())
            .is_some_and(|c| !c.est_fixed)
    }

    /// The plans block `id` was compiled from, one an instruction.
    pub fn plans(&self, id: u32) -> Option<&[Plan]> {
        self.blocks
            .get(id as usize)
            .and_then(|b| b.as_ref())
            .map(|c| c.plans.as_slice())
    }

    /// Compile block `id`; false when the emitter does not cover it.
    pub fn compile(&mut self, id: u32, b: &BlockIn) -> bool {
        let t0 = std::time::Instant::now();
        let ok = self.compile_timed(id, b);
        self.stats.compile_ns += t0.elapsed().as_nanos() as u64;
        ok
    }

    fn compile_timed(&mut self, id: u32, b: &BlockIn) -> bool {
        // Compiled already (in the tier since its first dispatch, now promoted on Cranelift too).
        if self.has(id) {
            return true;
        }
        if self.code.full() {
            return false;
        }
        let stubs = self.stubs_of();
        let words = emit::estimate(b);
        let Some(fast_at) = self.code.reserve_bytes(4 * words) else {
            return false;
        };
        let trim = |code: &mut code::Code, n: usize| code.trim(fast_at, n);
        let Some(f) = emit::emit(b, emit::Form::Fast, fast_at, stubs) else {
            trim(&mut self.code, 0);
            self.stats.refused += 1;
            return false;
        };
        if f.words.len() > words {
            trim(&mut self.code, 0);
            self.stats.refused += 1;
            return false;
        }
        trim(&mut self.code, f.words.len());
        dump(b.start, "fast", fast_at, &f.words);
        self.code.write(fast_at, &f.words);
        self.stats.blocks += 1;
        self.stats.hot_words += f.hot as u64;
        self.stats.guest_insns += b.insns.len() as u64;
        self.stats.insns_callout += f.callouts as u64;
        let sites: Vec<(u64, u32, u64)> = f
            .links
            .iter()
            .map(|&(site, pc, stub)| (fast_at + 4 * site as u64, pc, fast_at + 4 * stub as u64))
            .collect();
        if self.blocks.len() <= id as usize {
            self.blocks.resize_with(id as usize + 1, || None);
        }
        let linked = b.chain && b.table;
        self.blocks[id as usize] = Some(Compiled {
            start: b.start,
            fast: fast_at,
            precise: 0,
            shape: (
                b.bottom,
                b.chain,
                b.table,
                b.func_entry,
                b.flat,
                b.self_nest,
                b.rom,
            ),
            charge: b.charge.cloned(),
            sites: sites.clone(),
            counts: f.counts,
            spec: f.spec,
            plans: b.plans.to_vec(),
            linked,
            est_fixed: f.est_fixed,
        });
        if self.precise_eager {
            self.emit_precise(id, b.insns, true);
        }
        if !linked {
            return true;
        }
        // This block's sites: link the ones whose target is compiled.
        for &(site, pc, stub) in &sites {
            self.sites_to.entry(pc).or_default().push((id, site, stub));
            let target = if self.self_link == Some(b.start) {
                Some(fast_at)
            } else {
                self.by_pc.get(&pc).and_then(|&t| self.fast(t))
            };
            if let Some(t) = target {
                self.code.patch_branch(site, t);
                self.stats.links += 1;
            }
        }
        // Sites elsewhere aimed at this block.
        if self.self_link.is_none() {
            if let Some(v) = self.sites_to.get(&b.start) {
                for &(_, site, _) in v {
                    self.code.patch_branch(site, fast_at);
                    self.stats.links += 1;
                }
            }
        }
        self.by_pc.insert(b.start, id);
        let slot = ((b.start >> 1) & TABLE_MASK) as usize;
        self.table[slot] = Entry {
            pc: b.start,
            _pad: 0,
            func: fast_at,
        };
        true
    }

    fn fast(&self, id: u32) -> Option<u64> {
        self.blocks.get(id as usize)?.as_ref().map(|c| c.fast)
    }

    /// The entry of block `id`'s fast or precise form; the precise form is compiled now, into
    /// the cold region, the first time a budget tail asks for it (`insns`: the block's decode,
    /// as the fast form was compiled from). `None` when the block is not in the tier or its
    /// precise form does not compile (the dispatcher then runs the tail as before the tier).
    pub fn entry(&mut self, id: u32, precise: bool, insns: &[Decoded]) -> Option<u64> {
        let c = self.blocks.get(id as usize)?.as_ref()?;
        if !precise {
            return Some(c.fast);
        }
        if c.precise != 0 {
            return Some(c.precise);
        }
        self.emit_precise(id, insns, false)
    }

    /// Emit block `id`'s precise form, into the cold region or (`hot`) after the code emitted
    /// last; its entry.
    fn emit_precise(&mut self, id: u32, insns: &[Decoded], hot: bool) -> Option<u64> {
        if self.code.full() {
            return None;
        }
        let c = self.blocks.get(id as usize)?.as_ref()?;
        let t0 = std::time::Instant::now();
        let (bottom, chain, table, func_entry, flat, self_nest, rom) = c.shape;
        let b = BlockIn {
            id,
            start: c.start,
            insns,
            plans: &c.plans,
            bottom,
            chain,
            table,
            func_entry,
            flat,
            self_nest,
            rom,
            pure: None,
            charge: c.charge.as_ref(),
            fetch: None,
        };
        let stubs = self.stubs_of();
        let words = emit::estimate(&b);
        let at = if hot {
            self.code.reserve_bytes(4 * words)?
        } else {
            self.code.reserve_cold_bytes(4 * words)?
        };
        let out = emit::emit(&b, emit::Form::Precise, at, stubs).filter(|p| p.words.len() <= words);
        let trim = |code: &mut code::Code, n: usize| {
            if hot {
                code.trim(at, n)
            } else {
                code.trim_cold(at, n)
            }
        };
        let Some(p) = out else {
            trim(&mut self.code, 0);
            self.stats.refused_precise += 1;
            return None;
        };
        trim(&mut self.code, p.words.len());
        dump(b.start, "precise", at, &p.words);
        self.code.write(at, &p.words);
        self.stats.precise_compiled += 1;
        self.stats.compile_ns += t0.elapsed().as_nanos() as u64;
        if let Some(c) = self.blocks[id as usize].as_mut() {
            c.precise = at;
        }
        Some(at)
    }

    /// Whether the code buffer is (nearly) full: the translator flushes.
    pub fn full(&self) -> bool {
        self.code.full()
    }

    /// Bytes of code in the hot region (stubs and fast forms) and the cold one (precise forms).
    pub fn code_hot_cold(&self) -> (usize, usize) {
        self.code.used_hot_cold()
    }

    /// Block `id` is dropped by the translator: unlink every branch into it, forget its sites.
    pub fn remove(&mut self, id: u32) {
        let Some(c) = self.blocks.get_mut(id as usize).and_then(|b| b.take()) else {
            return;
        };
        if !c.linked {
            return;
        }
        if self.by_pc.get(&c.start) == Some(&id) {
            self.by_pc.remove(&c.start);
            if let Some(v) = self.sites_to.get(&c.start) {
                for &(_, site, stub) in v {
                    self.code.patch_branch(site, stub);
                }
            }
            let slot = ((c.start >> 1) & TABLE_MASK) as usize;
            if self.table[slot].pc == c.start {
                self.table[slot] = Entry {
                    pc: 1,
                    _pad: 0,
                    func: self.miss,
                };
            }
        }
        for (_, pc, _) in c.sites {
            if let Some(v) = self.sites_to.get_mut(&pc) {
                v.retain(|e| e.0 != id);
            }
        }
    }

    /// What [`enter`] needs: the trampoline and the table.
    pub fn door(&self) -> (u64, *const Entry) {
        debug_assert!(self.trampoline != 0);
        (self.trampoline, self.table.as_ptr())
    }

    /// Whether the code buffer can hold more.
    pub fn code_bytes(&self) -> usize {
        self.code.used()
    }
}

/// `EMU_XY_PIN_DUMP=DIR`: a block's form as raw words (diagnostics; derived from the image when
/// it runs one, so DIR stays outside the repository).
fn dump(start: u32, tag: &str, at: u64, words: &[u32]) {
    if let Some(dir) = std::env::var_os("EMU_XY_PIN_DUMP") {
        let dir = std::path::Path::new(&dir);
        let bytes: Vec<u8> = words.iter().flat_map(|x| x.to_le_bytes()).collect();
        let name = format!("{start:08x}-{tag}-{at:x}.bin");
        let _ = std::fs::write(dir.join(name), bytes);
    }
}

/// Run pinned code at `entry` (a fast or precise entry of a live block, `mode` saying which)
/// through the trampoline of [`PinTier::door`], returning the exit code. A free function, so
/// that no reference into the translator (which owns the tier) is held while the code and
/// its call-outs run.
///
/// # Safety
/// As `Jit::run`: `ctx` and `regs` live, `ctx`'s fields set for this entry by the dispatcher,
/// no Rust reference into the translator or bus held across the call; `door` from the
/// translator's live tier, `entry` one of its live blocks.
#[allow(unsafe_code)]
pub unsafe fn enter(
    door: (u64, *const Entry),
    ctx: *mut Ctx,
    regs: *mut Regs,
    entry: u64,
    mode: u64,
) -> i64 {
    type Tramp = unsafe extern "C" fn(*mut Ctx, *mut Regs, u64, u64, *const Entry) -> i64;
    // SAFETY: the trampoline was written into the tier's executable buffer by `new` with
    // exactly this C signature, and the buffer lives as long as the tier.
    let f: Tramp = unsafe { std::mem::transmute::<usize, Tramp>(door.0 as usize) };
    // SAFETY: the caller's obligations above; the code at `entry` is a block the tier emitted
    // and has not dropped (blocks are dropped only between runs or, by a store into code, by a
    // call-out after which the block leaves at once).
    unsafe { f(ctx, regs, entry, mode, door.1) }
}

/// A `u32` register of `regs` by its byte offset (a `Plan`'s `Loc::Off`).
/// The address register at `Regs` offset `o` ([`reg_at`]; `u32::MAX` for another).
pub(crate) fn reg_value(regs: &Regs, o: u32) -> u32 {
    reg_at(regs, o)
}

fn reg_at(regs: &Regs, o: u32) -> u32 {
    let r = |k: usize, v: &[u32]| v[k];
    let at = |base: usize, n: usize| (o as usize).wrapping_sub(base) / 4 < n;
    let k = |base: usize| (o as usize - base) / 4;
    if at(offset_of!(Regs, r), 8) {
        r(k(offset_of!(Regs, r)), &regs.r)
    } else if at(offset_of!(Regs, p), 6) {
        r(k(offset_of!(Regs, p)), &regs.p)
    } else if o as usize == offset_of!(Regs, sp) {
        regs.sp
    } else if o as usize == offset_of!(Regs, fp) {
        regs.fp
    } else if at(offset_of!(Regs, i), 4) {
        r(k(offset_of!(Regs, i)), &regs.i)
    } else if at(offset_of!(Regs, m), 4) {
        r(k(offset_of!(Regs, m)), &regs.m)
    } else if at(offset_of!(Regs, b), 4) {
        r(k(offset_of!(Regs, b)), &regs.b)
    } else if at(offset_of!(Regs, l), 4) {
        r(k(offset_of!(Regs, l)), &regs.l)
    } else if o as usize == offset_of!(Regs, usp) {
        regs.usp
    } else {
        // Not an address register: no fill.
        u32::MAX
    }
}

/// The accesses of an instruction (`plan` slot 0, `par` the bundle's others) as the
/// registers before it give them: (address, store). For the map fills after a call-out; an
/// access left out only keeps missing the map.
fn accesses(plan: &Plan, par: Option<[Plan; 2]>, r: &Regs) -> Vec<(u32, bool)> {
    let val = |o: Opnd| match o {
        Opnd::Reg(Loc::Off(off)) => Some(reg_at(r, off)).filter(|&v| v != u32::MAX),
        Opnd::Imm(v) => Some(v),
        _ => None,
    };
    let addr = |a: AddrPlan| -> Option<u32> {
        Some(match a {
            AddrPlan::Plain(o) => val(o)?,
            AddrPlan::Post(Loc::Off(off), _) => reg_at(r, off),
            AddrPlan::Post(..) => return None,
            AddrPlan::Offset(x, y) => val(x)?.wrapping_add(val(y)?),
            AddrPlan::FpMinus(k) => r.fp.wrapping_sub(k),
            AddrPlan::Push => r.sp.wrapping_sub(4),
            AddrPlan::Pop => r.sp,
        })
    };
    let mut v = Vec::new();
    let mut one = |p: &Plan| match *p {
        Plan::Load { addr: a, .. } => v.extend(addr(a).map(|x| (x, false))),
        Plan::Store { addr: a, .. } => v.extend(addr(a).map(|x| (x, true))),
        Plan::Push { .. } | Plan::PushSys { .. } => v.push((r.sp.wrapping_sub(4), true)),
        Plan::Pop { .. } | Plan::PopSys { .. } => v.push((r.sp, false)),
        Plan::PushMulti { d, p } => {
            let n = (8 - u32::from(d.min(8))) + (6 - u32::from(p.min(6)));
            if n > 0 {
                v.push((r.sp.wrapping_sub(4), true));
                v.push((r.sp.wrapping_sub(4 * n), true));
            }
        }
        Plan::PopMulti { d, p } => {
            let n = (8 - u32::from(d.min(8))) + (6 - u32::from(p.min(6)));
            if n > 0 {
                v.push((r.sp, false));
                v.push((r.sp.wrapping_add(4 * (n - 1)), false));
            }
        }
        Plan::Link { .. } => {
            v.push((r.sp.wrapping_sub(4), true));
            v.push((r.sp.wrapping_sub(8), true));
        }
        Plan::Unlink => {
            v.push((r.fp, false));
            v.push((r.fp.wrapping_add(4), false));
        }
        _ => {}
    };
    one(plan);
    if let Some(par) = par {
        for q in &par {
            one(q);
        }
    }
    v
}

/// The call-out of pinned code for instruction `idx` (low 32 bits; [`PI_MISS`] marks a map
/// miss of a compiled instruction) of block `block`: the instruction on the interpreter
/// (`exec_insn`, as `h_slow` runs it), with a compiled instruction's stores checked against
/// translated code (as `h_store` and the interpreted tier check them, `run_tier0`) and its
/// accesses' pages offered to the map (as `h_load`/`h_store` fill it); then the decision the
/// Cranelift tier's code makes after the instruction (`emit::Emitter::slow`, and for the
/// block's last instruction `end_block_inner`): continue (0), or leave ([`PL_LEAVE`]) with
/// `regs.pc` and `ctx.stop` as its exit stores them. CYCLES is counted for the instruction
/// while it runs (pinned code leaves it to the dispatcher), as the slow path sees it.
///
/// # Safety
/// As `helpers::h_load`: `ctx` the live context of the current `run`, called from pinned code
/// through the call-out thunk.
#[allow(unsafe_code)]
pub unsafe extern "C" fn p_insn(ctx: *mut Ctx, block: u64, idx: u64) -> u64 {
    // SAFETY: the dispatcher built `ctx` from live `&mut` borrows for the duration of this
    // entry into pinned code and touches neither while the code runs.
    let (tr, bus) = unsafe { ((*ctx).tr.as_mut().unwrap(), &mut *(*ctx).bus) };
    // SAFETY: plain fields of the live context (the call-out thunk stored `budget`).
    let (done, ccen, progress) = unsafe {
        (
            super::timed::cycles_done(&*ctx),
            (*ctx).ccen,
            (*ctx).progress(),
        )
    };
    tr.interp.progress = progress;
    let miss = idx & PI_MISS != 0;
    tr.interp.timed_priced = (idx >> PI_PRICED) as u32;
    let idx = (idx & 0xffff_ffff) as usize;
    if tr.ahead.on && leaves_ram(tr, bus, block as u32, idx) {
        let priced = std::mem::take(&mut tr.interp.timed_priced);
        tr.ahead.rest = Some(super::ahead::Rest {
            block: block as u32,
            at: idx,
            compiled: true,
            priced,
        });
        tr.interp.regs.pc = tr.blocks[block as usize].as_ref().unwrap().insns[idx].pc;
        return PL_LEAVE | EXIT_EXC as u64;
    }
    let b = tr.blocks[block as usize]
        .as_ref()
        .expect("call-out of a live block");
    // CYCLES counts the instruction while it runs (one, or its timed cost), as Cranelift stores
    // it before a slow call; `decide` takes it back out.
    let own = b
        .charge
        .as_deref()
        .map_or(1, |t| t.upto(idx + 1) - t.upto(idx));
    let done = done + own - 1;
    // The model prices the instruction's accesses at the end of its issue (`Ctx::own`).
    // SAFETY: a plain field of the live context.
    unsafe { (*ctx).own = own };
    tr.interp.timed_own = own;
    let count = !tr.interp.flat && ccen != 0;
    if count {
        let c = tr.interp.regs.cycles64().wrapping_add(done + 1);
        tr.interp.regs.set_cycles64(c);
    }
    let (bottom, nins) = (b.bottom, b.insns.len());
    let d = &b.insns[idx];
    let (pc, next, term, event, native, par) = (d.pc, d.next, d.term, d.event, !d.slow, d.par);
    if let Some(p) = tr.pin.as_mut() {
        p.stats.callouts += 1;
        p.stats.callouts_miss += u64::from(miss);
        p.stats.callouts_slow += u64::from(d.slow);
        if let Some(h) = p.hist.as_mut() {
            let kind = if d.slow {
                format!("slow {}", super::SlowKey::of(&d.insn).show())
            } else {
                let plan = p
                    .blocks
                    .get(block as usize)
                    .and_then(|c| c.as_ref())
                    .map_or(String::new(), |c| format!("{:?}", c.plans[idx]));
                let short: String = plan.chars().take(60).collect();
                let tag = if miss { "miss" } else { "plan" };
                let par = match par {
                    Some(q) => {
                        let f = |x: &Plan| format!("{x:?}").chars().take(70).collect::<String>();
                        format!(" +par [{} | {}]", f(&q[0]), f(&q[1]))
                    }
                    None => String::new(),
                };
                format!("{tag} {short}{par}")
            };
            *h.entry(kind).or_insert(0) += 1;
        }
    }
    let plan = tr
        .pin
        .as_ref()
        .and_then(|p| p.blocks.get(block as usize)?.as_ref())
        .map(|c| c.plans[idx]);
    // A lone load or store of a plain form: the Cranelift tier's own helpers (`h_load`,
    // `h_store`: the interpreter's access, the MMR status, the map fill, the store barrier),
    // then the register writes its code makes after them.
    let fast = plan
        .filter(|_| native && par.is_none())
        .and_then(|p| fast_access(ctx, tr, &p, pc));
    let st = match fast {
        Some(st) => st,
        None => exec(ctx, tr, bus, block as usize, idx, plan, native, pc),
    };
    // An exception may have come before the last of them.
    tr.interp.timed_priced = 0;
    decide(
        ctx,
        tr,
        st,
        (pc, next, term, event, native),
        (idx, nins, bottom),
        (done, count),
    )
}

/// Whether instruction `idx` of block `block` may reach anything but RAM, for a run ahead: by its
/// addresses where the plan gives them all.
#[cold]
#[inline(never)]
fn leaves_ram(
    tr: &mut super::Translator,
    bus: &mut dyn cpu_api::Bus,
    block: u32,
    idx: usize,
) -> bool {
    let d = &tr.blocks[block as usize]
        .as_ref()
        .expect("call-out of a live block")
        .insns[idx];
    let plan = tr
        .pin
        .as_ref()
        .and_then(|p| p.blocks.get(block as usize)?.as_ref())
        .map(|c| c.plans[idx])
        .filter(|_| !d.slow);
    if let Some(p) = plan {
        let a = accesses(&p, d.par, &tr.interp.regs);
        if a.len() >= d.insn.mem().count() {
            return a.iter().any(|&(a, w)| tr.leaves(bus, (a, 4, w)));
        }
    }
    tr.may_leave(&d.insn)
}

/// [`p_insn`]'s run of instruction `idx` of block `block` on the interpreter, with the
/// store barrier and the map fills of a compiled one: the helper status.
#[allow(clippy::too_many_arguments)]
#[allow(unsafe_code)]
fn exec(
    ctx: *mut Ctx,
    tr: &mut super::Translator,
    bus: &mut dyn cpu_api::Bus,
    block: usize,
    idx: usize,
    plan: Option<Plan>,
    native: bool,
    pc: u32,
) -> i64 {
    let b = tr.blocks[block].as_ref().expect("call-out of a live block");
    let d = &b.insns[idx];
    let next = d.next;
    let fills = match plan {
        Some(p) if native => accesses(&p, d.par, &tr.interp.regs),
        _ => Vec::new(),
    };
    if let Some(p) = tr.pin.as_mut() {
        for &(_, w) in &fills {
            p.stats.exec_mem[usize::from(w)] += 1;
        }
    }
    let mark = tr.mmr_mark();
    let before = std::mem::take(&mut tr.interp.turn_end);
    tr.interp.probe_store = None;
    tr.interp.checked_stores = native;
    let r = tr.interp.exec_insn(bus, pc, next, &d.insn);
    // SAFETY: `ctx` is the live context of this call-out.
    unsafe { tr.drain_timed(ctx) };
    tr.interp.checked_stores = false;
    let mmr = tr.interp.turn_end;
    tr.interp.turn_end |= before;
    let maps = tr.map_resync();
    // SAFETY: `ctx` is live (as in `p_insn`); `tr` does not reach the `Ctx` here, so this
    // write aliases no reference.
    unsafe { ((*ctx).map, (*ctx).pin_map) = maps };
    let mut st = match r {
        Ok(Ctl::Fall) if mmr => tr.mmr_status(bus, pc, mark),
        Ok(Ctl::Fall) => ST_OK,
        Ok(Ctl::Branch(t)) => {
            tr.interp.regs.pc = t;
            ST_BRANCH
        }
        Ok(Ctl::Idle) if tr.interp.flat => ST_OK,
        Ok(Ctl::Halt(HaltReason::Emulation)) if tr.interp.flat => ST_OK,
        Ok(Ctl::Idle) => ST_IDLE,
        Ok(Ctl::Halt(h)) => {
            tr.halt = Some(h);
            ST_HALT
        }
        Err(e) => {
            tr.exc = Some(e);
            ST_EXC
        }
    };
    if native && st != ST_EXC {
        if let Some((lo, hi)) = tr.interp.probe_store.take() {
            if tr.code_written(lo, hi.wrapping_sub(lo)) {
                st |= ST_EXIT;
            }
        }
        let same = mark.epoch == tr.interp.mmu.memo_epoch() && mark.gen == tr.interp.ram.gen();
        if same && matches!(st & !(ST_EXIT | ST_MMR), ST_OK | ST_BRANCH) {
            for (a, w) in fills {
                if !Interp::is_mmr(a) {
                    tr.map_fill(a, w);
                }
            }
        }
    }
    tr.interp.probe_store = None;
    st
}

/// Write the `u32` register of `regs` at byte offset `o` (a `Plan`'s `Loc::Off`, one that
/// [`reg_at`] reads).
fn set_reg_at(regs: &mut Regs, o: u32, v: u32) {
    let o = o as usize;
    let slot = |base: usize, n: usize| (o.wrapping_sub(base) / 4 < n).then(|| (o - base) / 4);
    if let Some(k) = slot(offset_of!(Regs, r), 8) {
        regs.r[k] = v;
    } else if let Some(k) = slot(offset_of!(Regs, p), 6) {
        regs.p[k] = v;
    } else if o == offset_of!(Regs, sp) {
        regs.sp = v;
    } else if o == offset_of!(Regs, fp) {
        regs.fp = v;
    } else if let Some(k) = slot(offset_of!(Regs, i), 4) {
        regs.i[k] = v;
    } else if let Some(k) = slot(offset_of!(Regs, m), 4) {
        regs.m[k] = v;
    } else if let Some(k) = slot(offset_of!(Regs, b), 4) {
        regs.b[k] = v;
    } else if let Some(k) = slot(offset_of!(Regs, l), 4) {
        regs.l[k] = v;
    } else if o == offset_of!(Regs, usp) {
        regs.usp = v;
    }
}

/// The value of register operand `o` (a whole register [`reg_at`] reads, or an immediate).
fn opnd_val(r: &Regs, o: Opnd) -> Option<u32> {
    match o {
        Opnd::Reg(Loc::Off(off)) => Some(reg_at(r, off)).filter(|&v| v != u32::MAX),
        Opnd::Imm(v) => Some(v),
        _ => None,
    }
}

/// A lone `Plan::Load` / `Plan::Store` of a plain form (`[reg]`, `[abs]`, `[reg + x]`,
/// `[fp - k]`, the plain post-modifies) as the Cranelift tier's code makes it: the address
/// from the registers, `h_load` / `h_store`, then the destination (extended to the width) and
/// the pointer update written. `None`: not such a form (the interpreter runs it).
#[allow(unsafe_code)]
fn fast_access(ctx: *mut Ctx, tr: &mut super::Translator, p: &Plan, pc: u32) -> Option<i64> {
    use super::plan::Post;
    let r = &tr.interp.regs;
    let a = match *p {
        Plan::Load { addr, .. } | Plan::Store { addr, .. } => addr,
        _ => return None,
    };
    let known = |o: u32| reg_at(r, o) != u32::MAX;
    let (addr, ptr, post) = match a {
        AddrPlan::Plain(o) => (opnd_val(r, o)?, None, 0),
        AddrPlan::Offset(x, y) => (opnd_val(r, x)?.wrapping_add(opnd_val(r, y)?), None, 0),
        AddrPlan::FpMinus(k) => (r.fp.wrapping_sub(k), None, 0),
        AddrPlan::Post(Loc::Off(o), Post::Plain(Loc::Off(o2), k)) if o2 == o && known(o) => {
            (reg_at(r, o), Some(o), k as u32)
        }
        AddrPlan::Post(Loc::Off(o), Post::PlainReg(Loc::Off(o2), Loc::Off(m)))
            if o2 == o && known(o) && known(m) =>
        {
            (reg_at(r, o), Some(o), reg_at(r, m))
        }
        // `I += k` / `I += M` with circular buffering (`dag::modify`): the new value as the
        // increment, so the update below writes it.
        AddrPlan::Post(Loc::Off(o), Post::Dag(n, k)) if known(o) && n < 4 => {
            let i = reg_at(r, o);
            let nv = crate::interp::dag::modify(i, k, r.l[n], r.b[n]);
            (i, Some(o), nv.wrapping_sub(i))
        }
        AddrPlan::Post(Loc::Off(o), Post::DagReg(n, Loc::Off(m)))
            if known(o) && known(m) && n < 4 =>
        {
            let i = reg_at(r, o);
            let nv = crate::interp::dag::modify(i, reg_at(r, m) as i32, r.l[n], r.b[n]);
            (i, Some(o), nv.wrapping_sub(i))
        }
        _ => return None,
    };
    let st = match *p {
        Plan::Load {
            dst, width, signed, ..
        } => {
            let (Opnd::Reg(Loc::Off(d)) | Opnd::Lo(Loc::Off(d)) | Opnd::Hi(Loc::Off(d))) = dst
            else {
                return None;
            };
            if !known(d) || Some(d) == ptr || !matches!(width, 1 | 2 | 4) {
                return None;
            }
            // SAFETY: `ctx` is the live context the call-out was made with (`p_insn`).
            let res = unsafe { super::helpers::h_load(ctx, pc, addr, width) };
            let st = res >> 32;
            if st == ST_EXC {
                return Some(ST_EXC);
            }
            let raw = res as u32;
            let v = match (width, signed) {
                (1, true) => raw as u8 as i8 as u32,
                (1, false) => raw as u8 as u32,
                (2, true) => raw as u16 as i16 as u32,
                (2, false) => raw as u16 as u32,
                _ => raw,
            };
            let regs = &mut tr.interp.regs;
            let cur = reg_at(regs, d);
            let v = match dst {
                Opnd::Lo(_) => (cur & 0xffff_0000) | (v & 0xffff),
                Opnd::Hi(_) => (cur & 0xffff) | (v << 16),
                _ => v,
            };
            set_reg_at(regs, d, v);
            st
        }
        Plan::Store { src, width, .. } => {
            let v = match src {
                Opnd::Reg(Loc::Off(o)) if known(o) => reg_at(r, o),
                Opnd::Lo(Loc::Off(o)) if known(o) => reg_at(r, o) & 0xffff,
                Opnd::Hi(Loc::Off(o)) if known(o) => reg_at(r, o) >> 16,
                Opnd::Byte(Loc::Off(o)) if known(o) => reg_at(r, o) & 0xff,
                Opnd::Imm(v) => v,
                _ => return None,
            };
            if !matches!(width, 1 | 2 | 4) {
                return None;
            }
            // SAFETY: as for the load.
            let st = unsafe { super::helpers::h_store(ctx, pc, addr, width, v) };
            if st == ST_EXC {
                return Some(ST_EXC);
            }
            st
        }
        _ => return None,
    };
    if let Some(o) = ptr {
        let regs = &mut tr.interp.regs;
        let nv = reg_at(regs, o).wrapping_add(post);
        set_reg_at(regs, o, nv);
    }
    Some(st)
}

/// [`p_insn`]'s decision after the instruction ran with status `st`: the Cranelift tier's
/// (`emit::Emitter::slow`, `status_check`, and for the block's last instruction
/// `end_block_inner`), with CYCLES put back to the pinned code's base.
#[allow(unsafe_code)]
fn decide(
    ctx: *mut Ctx,
    tr: &mut super::Translator,
    st: i64,
    (pc, next, term, event, native): (u32, u32, bool, bool, bool),
    (idx, nins, bottom): (usize, usize, bool),
    (done, count): (u64, bool),
) -> u64 {
    let uncount = |tr: &mut super::Translator, k: u64| {
        if count {
            let c = tr.interp.regs.cycles64().wrapping_sub(k);
            tr.interp.regs.set_cycles64(c);
        }
    };
    let last = idx + 1 == nins;
    // Leave after the instruction at `at` with `code` and `stop`.
    let leave = |tr: &mut super::Translator, code: i64, at: u32, stop: Option<i64>| -> u64 {
        tr.interp.regs.pc = at;
        if let Some(s) = stop {
            // SAFETY: `ctx` is live (as in `p_insn`); no reference aliases it here.
            unsafe { (*ctx).stop = s };
        }
        if let Some(p) = tr.pin.as_mut() {
            p.stats.callout_leaves += 1;
        }
        PL_LEAVE | PL_AFTER | code as u64
    };
    match st {
        ST_EXC => {
            uncount(tr, done);
            // A compiled instruction's exception leaves the pc on it (the shared exception exit);
            // a slow one's as the interpreter set it (RETX-relative for EXCPT), as `h_slow`.
            if native {
                tr.interp.regs.pc = pc;
            }
            if let Some(p) = tr.pin.as_mut() {
                p.stats.callout_leaves += 1;
            }
            return PL_LEAVE | EXIT_EXC as u64;
        }
        ST_BRANCH => {
            uncount(tr, done + 1);
            let t = tr.interp.regs.pc;
            return leave(tr, EXIT_EVENT, t, Some(1));
        }
        ST_IDLE | ST_HALT => {
            uncount(tr, done + 1);
            let code = if st == ST_IDLE { EXIT_IDLE } else { EXIT_HALT };
            return leave(tr, code, next, None);
        }
        _ => {}
    }
    uncount(tr, done + 1);
    let a = tr.interp.regs.astat;
    let mismatch = ((a >> 12) ^ (a >> 2)) & 1 != 0 || ((a >> 24) ^ (a >> 3)) & 1 != 0;
    let mmrbit = (st & ST_MMR) >> 2;
    let exit = st & ST_EXIT != 0;
    if !last {
        if exit || mismatch {
            return leave(tr, EXIT_EVENT, next, Some(mmrbit));
        }
        return 0;
    }
    // The block's last instruction: what `end_block_inner` does before chaining.
    if !(event || exit || mismatch) {
        return 0;
    }
    let mut stop = i64::from(term);
    let mut at = next;
    if bottom {
        at = tr.interp.loop_fallthrough(pc, next);
        if !term && at != next {
            stop = 1;
        }
    }
    leave(tr, EXIT_EVENT, at, Some(mmrbit | stop))
}

/// A Dsp32Mac / Dsp32Mult slot alone (`Plan::Mac`, word `w`, `MacKind` code `kind`) on the
/// register file: the interpreter's `apply_mac`, as Cranelift's `h_mac` runs it (its flags
/// written with their copies, so NZCV can hold them after).
///
/// # Safety
/// As [`p_insn`].
#[allow(unsafe_code)]
pub unsafe extern "C" fn p_mac(ctx: *mut Ctx, w: u64, kind: u64) -> u64 {
    use crate::decode::MacKind;
    // SAFETY: as in `p_insn`.
    let tr = unsafe { (*ctx).tr.as_mut().unwrap() };
    let kind = match kind {
        1 => MacKind::Trad,
        2 => MacKind::Mult16,
        3 => MacKind::Mult32,
        4 => MacKind::Cmplx,
        _ => return 0,
    };
    let w = w as u32;
    if let Some(h) = tr.pin.as_mut().and_then(|p| p.hist.as_mut()) {
        *h.entry(format!("mac {kind:?} {w:#010x}")).or_insert(0) += 1;
    }
    let r = &mut tr.interp.regs;
    let (src0, src1) = (r.r[((w >> 3) & 7) as usize], r.r[(w & 7) as usize]);
    let (a0, a1) = (r.a0, r.a1);
    crate::interp::exec::apply_mac(r, src0, src1, a0, a1, kind, w);
    0
}

/// The `func_entry` hook for a pinned `CALL` to `target` at its block's end, as Cranelift's
/// `h_entry` calls it. Through the leaf thunk: the hook (`cpu_api::PcHook`) is
/// given the address alone and reaches no core state, so neither the registers nor CYCLES need
/// to be in `Regs` for it.
///
/// # Safety
/// As [`p_insn`], called through the leaf call-out thunk.
#[allow(unsafe_code)]
pub unsafe extern "C" fn p_entry(ctx: *mut Ctx, target: u64) -> u64 {
    // SAFETY: as in `p_insn`.
    let tr = unsafe { (*ctx).tr.as_mut().unwrap() };
    if let Some(p) = tr.pin.as_mut() {
        p.stats.entry_calls += 1;
    }
    if let Some(h) = tr.interp.hooks.func_entry.as_mut() {
        h(target as u32);
    }
    0
}

/// A lone plain load or store of a compiled instruction whose probe missed the map
/// (`emit::E::lean_miss`), through the leaf thunk: what [`p_insn`] does for it
/// (`fast_access`: `h_load`/`h_store`, the Cranelift tier's own helpers, with CYCLES counted
/// for the instruction while they run) and its decision for an instruction that is not its
/// block's last (`decide`), without the pinned state in `Regs`: neither helper reads the
/// registers pinned code holds (the address and the value are the arguments; MMRs, the map,
/// the store barrier and the CPLBs read none of them). `desc`: the pc (bits 0-31), the width
/// (32-34), a store (35), the instruction's length (36-39). Returns the loaded value (raw, its
/// width zero-extended) in bits 0-31; bit 63 set: leave, after the instruction with
/// `EXIT_EVENT` (bit 62; `ctx.stop` stored) or before it with `EXIT_EXC` (the exception
/// recorded).
///
/// # Safety
/// As [`p_insn`], called through the leaf call-out thunk with `ctx.budget` the budget before
/// the instruction.
#[allow(unsafe_code)]
pub unsafe extern "C" fn p_mem(ctx: *mut Ctx, addr: u64, desc: u64, val: u64, site: u64) -> u64 {
    // SAFETY: as in `p_insn`.
    let (tr, bus) = unsafe { ((*ctx).tr.as_mut().unwrap(), &mut *(*ctx).bus) };
    let (width, store) = ((desc >> 32) as u32 & 7, (desc >> 35) & 1 != 0);
    let at = ((site >> 8) as u32, (site & 0xff) as usize);
    if tr.ahead.on && tr.leaves(bus, (addr as u32, width, store)) {
        tr.ahead.rest = Some(super::ahead::Rest {
            block: at.0,
            at: at.1,
            compiled: true,
            priced: 0,
        });
        return 1 << 63;
    }
    // SAFETY: `ctx` is the live context this call was made with; no reference is held into it.
    if let Some(r) = unsafe { sys_mmr(ctx, addr, desc, val, site) } {
        return r;
    }
    // SAFETY: as above.
    let tr = unsafe { (*ctx).tr.as_mut().unwrap() };
    // SAFETY: plain fields of the live context (the code stored `budget`).
    let (done, ccen) = unsafe { (super::timed::cycles_done(&*ctx), (*ctx).ccen) };
    let count = !tr.interp.flat && ccen != 0;
    if count {
        let c = tr.interp.regs.cycles64().wrapping_add(done + 1);
        tr.interp.regs.set_cycles64(c);
    }
    if let Some(p) = tr.pin.as_mut() {
        p.stats.callouts += 1;
        p.stats.callouts_miss += 1;
        p.stats.mem_lean += 1;
    }
    let pc = desc as u32;
    let width = ((desc >> 32) & 7) as u32;
    let store = (desc >> 35) & 1 != 0;
    // The instruction's static cost (`Ctx::own`), for the model's access time.
    // SAFETY: a plain field of the live context.
    unsafe { (*ctx).own = (desc >> 40) & 0xffff };
    let mark = tr.mmr_mark();
    let (st, v) = if store {
        // SAFETY: `ctx` is the live context this call was made with.
        (
            unsafe { super::helpers::h_store(ctx, pc, addr as u32, width, val as u32) },
            0,
        )
    } else {
        // SAFETY: as for the store.
        let r = unsafe { super::helpers::h_load(ctx, pc, addr as u32, width) };
        (r >> 32, r as u32)
    };
    // `decide` for a compiled instruction that is not the block's last.
    let tr = unsafe { (*ctx).tr.as_mut().unwrap() };
    let uncount = |tr: &mut super::Translator, k: u64| {
        if count {
            let c = tr.interp.regs.cycles64().wrapping_sub(k);
            tr.interp.regs.set_cycles64(c);
        }
    };
    if st == ST_EXC {
        uncount(tr, done);
        if let Some(p) = tr.pin.as_mut() {
            p.stats.callout_leaves += 1;
        }
        return 1 << 63;
    }
    uncount(tr, done + 1);
    if st == ST_EXIT && Interp::is_mmr(addr as u32) {
        // SAFETY: `ctx` is live, and no reference is into it or into the bus it lends.
        if let Some(on) = unsafe { turn_after_mmr(ctx, tr, mark, desc, site) } {
            return 1 << 63 | on | u64::from(v);
        }
    }
    if st & ST_EXIT != 0 {
        // SAFETY: `ctx` is live; no reference aliases it here.
        unsafe { (*ctx).stop = (st & ST_MMR) >> 2 };
        if let Some(p) = tr.pin.as_mut() {
            p.stats.callout_leaves += 1;
        }
        return 1 << 63 | 1 << 62 | u64::from(v);
    }
    u64::from(v)
}

/// The rest of [`p_mem`] for the access that nearly all of its calls make in a boot: a word of a
/// system MMR, by a timed core in supervisor mode. The same steps, but for those that such an
/// access cannot need: it changes neither the core's own registers (the maps stay as they are) nor
/// translated code. `None`: the access is another; nothing has changed.
///
/// # Safety
/// As [`p_mem`].
#[inline]
#[allow(unsafe_code)]
unsafe fn sys_mmr(ctx: *mut Ctx, addr: u64, desc: u64, val: u64, site: u64) -> Option<u64> {
    use super::timed::UNIT;
    // SAFETY: by the contract: plain fields, and what the context lends, no reference into it.
    let (tr, bus, run_n, run_budget, budget, unit, ccen) = unsafe {
        let c = &*ctx;
        (
            c.tr.as_mut().unwrap(),
            &mut *c.bus,
            c.run_n,
            c.run_budget,
            c.budget,
            c.unit,
            c.ccen,
        )
    };
    let (addr, pc, store) = (addr as u32, desc as u32, (desc >> 35) & 1 != 0);
    if (desc >> 32) & 7 != 4 || unit != UNIT {
        return None;
    }
    let own = (desc >> 40) & 0xffff;
    let mark = tr.mmr_mark();
    let shift = UNIT.trailing_zeros();
    let done = ((run_budget >> shift) - (budget >> shift)).max(0) as u64;
    let was = (tr.interp.progress, tr.interp.timed_own);
    tr.interp.progress = run_n + done;
    tr.interp.timed_own = own;
    let Some(r) = tr
        .interp
        .sys_mmr_word(bus, pc, addr, store.then_some(val as u32))
    else {
        (tr.interp.progress, tr.interp.timed_own) = was;
        return None;
    };
    // SAFETY: a plain field of the live context.
    unsafe { (*ctx).own = own };
    tr.stats.mem_calls[usize::from(store)] += 1;
    if let Some(p) = tr.pin.as_mut() {
        p.stats.callouts += 1;
        p.stats.callouts_miss += 1;
        p.stats.mem_lean += 1;
    }
    // SAFETY: as above.
    unsafe { tr.drain_timed(ctx) };
    let v = match r {
        Ok(v) => v,
        Err(e) => {
            // The instruction is counted, as the slow path leaves it.
            if ccen != 0 {
                let n = tr.interp.regs.cycles64().wrapping_add(1);
                tr.interp.regs.set_cycles64(n);
            }
            tr.exc = Some(e);
            if let Some(p) = tr.pin.as_mut() {
                p.stats.callout_leaves += 1;
            }
            return Some(1 << 63);
        }
    };
    if tr.mmr_status(bus, pc, mark) == ST_MMR {
        return Some(u64::from(v));
    }
    // SAFETY: as in `p_mem`.
    if let Some(on) = unsafe { turn_after_mmr(ctx, tr, mark, desc, site) } {
        return Some(1 << 63 | on | u64::from(v));
    }
    // SAFETY: `ctx` is live.
    unsafe { (*ctx).stop = 0 };
    if let Some(p) = tr.pin.as_mut() {
        p.stats.callout_leaves += 1;
    }
    Some(1 << 63 | 1 << 62 | u64::from(v))
}

/// After an MMR access of [`p_mem`] that ends the running turn: begin the next turn of the run
/// (`Ctx::turns`) here, as the dispatcher's visit would, with the poll a turn starts with. `None`:
/// the visit has something else to do, and nothing has changed. Otherwise what `p_mem` returns
/// with bit 63: bit 61, go on at the next instruction, a block's start as after that visit; or
/// bit 62, leave there for a pending event, in the new turn.
///
/// # Safety
/// `ctx` is the live context of the current entry into pinned code, with no reference into it, and
/// none into the bus it lends.
#[allow(unsafe_code)]
unsafe fn turn_after_mmr(
    ctx: *mut Ctx,
    tr: &mut super::Translator,
    mark: super::MmrMark,
    desc: u64,
    site: u64,
) -> Option<u64> {
    use super::timed::{TICK, UNIT};
    // SAFETY: by the contract.
    let (c, bus) = unsafe { (&mut *ctx, &mut *(*ctx).bus) };
    let own = (desc >> 40) & 0xffff;
    if c.turns == 0
        || own == 0xffff
        || mark.turn_end
        || mark.epoch != tr.interp.mmu.memo_epoch()
        || mark.gen != tr.interp.ram.gen()
    {
        return None;
    }
    // The budget after the instruction, and the cycles run.
    let units = UNIT * own as i64 + TICK * (site >> 40) as i64 + 1;
    let after = c.budget - units;
    let n = c.run_n + (c.run_budget.div_euclid(UNIT) - after.div_euclid(UNIT)).max(0) as u64;
    let late = n.checked_sub(c.soft)?;
    let from_stop = c.from_stop != 0;
    let used = if from_stop {
        late + c.turn_step
    } else {
        late / c.turn_step + 1
    };
    if used > c.turns {
        return None;
    }
    if !tr.ahead.on && !from_stop {
        c.turns_begun += 1;
        c.late[0] += u64::from(late > 0);
        c.late[1] += late;
        c.late[2] = c.late[2].max(late);
    }
    let gone = if from_stop { used } else { used * c.turn_step };
    c.turns -= used;
    c.turns_used += used;
    c.soft += gone;
    c.run_budget += UNIT * gone as i64;
    c.budget += UNIT * gone as i64;
    c.stop = 0;
    tr.interp.poll(bus);
    tr.interp.mmr_seen = false;
    tr.interp.turn_end = false;
    tr.interp.sync_mode();
    if let Some(p) = tr.pin.as_mut() {
        p.stats.mmr_turns += 1;
    }
    Some(if tr.interp.pending_event().is_some() {
        1 << 62
    } else {
        1 << 61
    })
}

/// A compiled `RTI` (`op` `SYS_RTI`) or `RAISE n` (`SYS_RAISE`): Cranelift's `h_sys` (IPEND or
/// ILAT and the model line, which read none of the pinned state), with CYCLES counted for the
/// instruction while it runs, as Cranelift stores it before the call (`call_sys`).
///
/// # Safety
/// As [`p_insn`], called through the leaf call-out thunk with `ctx.budget` the budget before
/// the instruction.
#[allow(unsafe_code)]
pub unsafe extern "C" fn p_sys(ctx: *mut Ctx, op: u64, n: u64) -> u64 {
    // SAFETY: as in `p_insn`.
    let tr = unsafe { (*ctx).tr.as_mut().unwrap() };
    // SAFETY: plain fields of the live context (the code stored `budget`).
    let (done, ccen) = unsafe { (super::timed::cycles_done(&*ctx), (*ctx).ccen) };
    let count = !tr.interp.flat && ccen != 0;
    if count {
        let c = tr.interp.regs.cycles64().wrapping_add(done + 1);
        tr.interp.regs.set_cycles64(c);
    }
    if let Some(p) = tr.pin.as_mut() {
        p.stats.sys_calls += 1;
    }
    // SAFETY: `ctx` is the live context this call was made with.
    unsafe { super::helpers::h_sys(ctx, op as u32, n as u32) };
    // SAFETY: as above.
    let tr = unsafe { (*ctx).tr.as_mut().unwrap() };
    if count {
        let c = tr.interp.regs.cycles64().wrapping_sub(done + 1);
        tr.interp.regs.set_cycles64(c);
    }
    0
}

/// A call of a ROM routine at the end of a pinned block (`BlockIn::rom`, the static target `pc`
/// the `Rom` trap slot held at compile time), served in the run:
/// what the dispatcher's loop does between pinned code leaving with `EXIT_OK` at `pc` and its
/// entry into the block the service returns to, in the same order and with the same tests
/// (`Translator::run_blocks`), and the service itself through the dispatcher's own
/// [`super::Translator::serve_trap`]. Wherever the loop would do anything else first (end the
/// run, take an event, step a wait-loop witness, compile, enter the precise form...), this
/// leaves for it at that point with the state the loop has there, so the loop goes on as it
/// would have. Returns 0 to go on at `ctx.pin_next` (the fast entry of the block at
/// `regs.pc`), or [`PL_LEAVE`] with the exit code: `EXIT_OK` (the loop continues from its top
/// at `regs.pc`), `EXIT_ROM_END` or `EXIT_ROM_BKPT` (`Served::End`, `Served::No`).
///
/// # Safety
/// As [`p_insn`], called through the call-out thunk at a block's end (every instruction of the
/// block done; `ctx.budget` the budget after it).
#[allow(unsafe_code)]
pub unsafe extern "C" fn p_rom(ctx: *mut Ctx, pc: u64) -> u64 {
    use super::ctx::{EXIT_OK, EXIT_ROM_BKPT, EXIT_ROM_END};
    use super::Served;
    let pc = pc as u32;
    // SAFETY: as in `p_insn`.
    let (tr, bus) = unsafe { ((*ctx).tr.as_mut().unwrap(), &mut *(*ctx).bus) };
    // SAFETY: plain fields of the live context (the call-out thunk stored `budget`).
    let (done, ccen, mut n, stop, soft, mut remaining) = unsafe {
        (
            super::timed::cycles_done(&*ctx),
            (*ctx).ccen,
            (*ctx).progress(),
            (*ctx).stop,
            (*ctx).soft,
            (*ctx).budget,
        )
    };
    if let Some(p) = tr.pin.as_mut() {
        p.stats.rom_calls += 1;
    }
    // The state at the exit the unlinked site would make: the pc is the target.
    tr.interp.regs.pc = pc;
    let before = |tr: &mut super::Translator| {
        if let Some(p) = tr.pin.as_mut() {
            p.stats.rom_before += 1;
        }
        PL_LEAVE | EXIT_OK as u64
    };
    // The loop's top after that exit (`stop` false: `ctx.stop` is 0 and the soft budget is not
    // used up, so `turn_end` does not matter).
    if !tr.serves || n >= soft || stop != 0 || tr.jit.bytes > super::CODE_LIMIT {
        return before(tr);
    }
    if tr.interp.mmr_seen {
        if bus.yield_requested() {
            return before(tr);
        }
        tr.interp.mmr_seen = false;
    }
    tr.interp.sync_mode();
    let pending = |tr: &super::Translator| !tr.interp.flat && tr.interp.pending_event().is_some();
    if pending(tr) || !tr.interp.trapped(pc) {
        return before(tr);
    }
    // The trap: the service, with CYCLES as the dispatcher has it after the exit.
    let count = !tr.interp.flat && ccen != 0;
    if count {
        let c = tr.interp.regs.cycles64().wrapping_add(done);
        tr.interp.regs.set_cycles64(c);
    }
    let at = n;
    let served = tr.serve_trap(bus, pc, &mut n, soft);
    // The cycles that the service took come off the budget, as those of code do.
    let took = (n - at) as i64;
    if count {
        let c = tr.interp.regs.cycles64().wrapping_sub(done + took as u64);
        tr.interp.regs.set_cycles64(c);
    }
    // SAFETY: as in `after` below.
    unsafe {
        remaining -= took * (*ctx).unit;
        (*ctx).budget = remaining;
    }
    match served {
        Served::On => {}
        Served::End => return PL_LEAVE | EXIT_ROM_END as u64,
        Served::No => return PL_LEAVE | EXIT_ROM_BKPT as u64,
    }
    // `Served::On`: the run goes on as a fresh run would start (its poll, no MMR access seen),
    // and the loop's next iteration up to its entry into the block at the new pc.
    tr.interp.mmr_seen = false;
    if n >= soft {
        // The service took the rest of the turn: its end, as after a stop point, for the
        // dispatcher.
        tr.interp.turn_end = true;
        // SAFETY: as in `after` below.
        unsafe { (*ctx).stop = 0 };
        return PL_LEAVE | EXIT_OK as u64;
    }
    tr.interp.poll(bus);
    // SAFETY: plain fields of the live context.
    unsafe {
        // The turns lent at the entry, looked at again as `lend_turns` would.
        if (*ctx).turns != 0 && bus.turns_over() {
            (*ctx).turns = 0;
        }
    }
    let after = |tr: &mut super::Translator| {
        // As the dispatcher's visit before the entry it would make next.
        tr.interp.turn_end = false;
        // SAFETY: `ctx` is live (as in `p_insn`); no reference aliases it here.
        unsafe { (*ctx).stop = 0 };
        if let Some(p) = tr.pin.as_mut() {
            p.stats.rom_after += 1;
        }
        PL_LEAVE | EXIT_OK as u64
    };
    if tr.jit.bytes > super::CODE_LIMIT || tr.pin_full() {
        return after(tr);
    }
    tr.interp.sync_mode();
    let npc = tr.interp.regs.pc;
    if pending(tr) || tr.interp.trapped(npc) || (tr.wl.on && tr.wl.active()) {
        return after(tr);
    }
    let lb = tr.interp.regs.lb;
    if (0..2).any(|k| u64::from(lb[k]) != tr.last_lb[k]) || tr.pin_skip.is_some() {
        return after(tr);
    }
    let sup = tr.interp.supervisor();
    let Some(id) = tr.lookup(npc, sup, false) else {
        return after(tr);
    };
    let Some(b) = tr.blocks[id as usize].as_ref() else {
        return after(tr);
    };
    // One longer than the budget left (the dispatcher's precise entry), or one the tier does
    // not hold (in tier 0, or to be compiled into the tier at this dispatch): the dispatcher's.
    let need = match b.charge.as_deref() {
        Some(t) => t.upto(b.insns.len()) as i64,
        None => b.insns.len() as i64,
    };
    if need > remaining.div_euclid(unsafe { (*ctx).unit }) {
        return after(tr);
    }
    if i64::from((tr.interp.regs.syscfg >> 8) & 1) != unsafe { (*ctx).bp } {
        return after(tr);
    }
    let Some(entry) = tr.pin.as_ref().and_then(|p| p.fast(id)) else {
        return after(tr);
    };
    if (tr.interp.regs.syscfg >> 1) & 1 != ccen as u32 {
        return after(tr);
    }
    // The wait-loop fast-forward's look at the first dispatch after a service (`wl_dispatch`):
    // a block still counting down its first dispatches counts one; any other look is the
    // dispatcher's.
    if tr.wl.on && soft.saturating_sub(n) >= super::wait::MIN_ROOM {
        let b = tr.blocks[id as usize].as_mut().expect("looked up");
        if b.wl_wait > 0 && b.wl_proof.is_none() {
            b.wl_wait -= 1;
        } else {
            return after(tr);
        }
    }
    // The entry: as the dispatcher sets the context for it (the budget, its base and the run's
    // count go on from this entry's), the map of the mode.
    tr.stats.dispatches += 1;
    tr.interp.turn_end = false;
    let maps = tr.map_resync();
    if let Some(p) = tr.pin.as_mut() {
        p.stats.rom_on += 1;
        p.stats.entries_fast += 1;
    }
    // SAFETY: `ctx` is live (as in `p_insn`); `tr` does not reach the `Ctx` here.
    unsafe {
        (*ctx).stop = 0;
        (*ctx).miss_cell = 0;
        (*ctx).exc_code = 0;
        ((*ctx).map, (*ctx).pin_map) = maps;
        (*ctx).pin_next = entry;
    }
    0
}

impl Asm {
    /// `b` to an absolute address from the word at `at` (an absolute address too).
    pub fn branch_word(at: u64, to: u64) -> Option<u32> {
        let d = (to as i64 - at as i64) / 4;
        if !(-(1 << 25)..(1 << 25)).contains(&d) {
            return None;
        }
        Some(0x1400_0000 | ((d as u32) & 0x03ff_ffff))
    }
}

/// The executable buffer: one `MAP_JIT` reservation, written with the thread's JIT write
/// protection off (`pthread_jit_write_protect_np`), so it is never writable and executable at
/// once for this thread.
mod code {
    #![allow(unsafe_code)]
    use std::ffi::c_void;

    unsafe extern "C" {
        fn pthread_jit_write_protect_np(enabled: i32);
        fn sys_icache_invalidate(start: *mut c_void, len: usize);
    }

    /// Where the cold region (each block's precise form, compiled when a budget tail first
    /// needs it) begins: the hot region below it holds the shared stubs and the fast forms, so
    /// the code that runs between turns stays compact. Both lie within a `b`'s
    /// range (128 MiB) of the stubs at the base.
    pub const COLD: usize = 96 << 20;
    /// The end of the usable part: a `b` from any block reaches the stubs.
    pub const END: usize = 127 << 20;

    pub struct Code {
        base: *mut u8,
        len: usize,
        pos: usize,
        cold: usize,
    }

    // SAFETY: the mapping is owned by this value and used by one thread at a time (the
    // translator that owns it).
    unsafe impl Send for Code {}

    impl Code {
        pub fn new(len: usize) -> Option<Code> {
            // `Drop` unmaps `len` bytes: map no more than that
            let len = len.min(END);
            // SAFETY: an anonymous private mapping at an address of the kernel's choosing.
            let p = unsafe {
                libc::mmap(
                    std::ptr::null_mut(),
                    len,
                    libc::PROT_READ | libc::PROT_WRITE | libc::PROT_EXEC,
                    libc::MAP_PRIVATE | libc::MAP_ANON | libc::MAP_JIT,
                    -1,
                    0,
                )
            };
            if p == libc::MAP_FAILED {
                return None;
            }
            Some(Code {
                base: p as *mut u8,
                len,
                pos: 0,
                cold: COLD,
            })
        }

        /// Either region is within 1 MiB of its end: the translator flushes.
        pub fn full(&self) -> bool {
            self.pos + (1 << 20) > COLD || self.cold + (1 << 20) > self.len
        }

        /// Bytes used, in both regions.
        pub fn used(&self) -> usize {
            self.pos + (self.cold - COLD)
        }

        /// Bytes used in the hot region (stubs and fast forms) and the cold one.
        pub fn used_hot_cold(&self) -> (usize, usize) {
            (self.pos, self.cold - COLD)
        }

        /// Reserve `n` bytes in the cold region; their address.
        pub fn reserve_cold_bytes(&mut self, n: usize) -> Option<u64> {
            let at = (self.cold + 15) & !15;
            if at + n > self.len {
                return None;
            }
            self.cold = at + n;
            Some(self.base as u64 + at as u64)
        }

        /// Give back (`words` 0) or shrink the last cold reservation, made at `at`.
        pub fn trim_cold(&mut self, at: u64, words: usize) {
            self.cold = (at - self.base as u64) as usize + 4 * words;
        }

        /// Reserve `words` words; returns their address.
        pub fn reserve(&mut self, words: usize) -> Option<u64> {
            self.reserve_bytes(4 * words)
        }

        pub fn reserve_bytes(&mut self, n: usize) -> Option<u64> {
            let at = (self.pos + 15) & !15;
            if at + n > COLD {
                return None;
            }
            self.pos = at + n;
            Some(self.base as u64 + at as u64)
        }

        /// Shrink the last reservation, made at `at`, to `words` words.
        pub fn trim(&mut self, at: u64, words: usize) {
            self.pos = (at - self.base as u64) as usize + 4 * words;
        }

        pub fn write(&mut self, at: u64, words: &[u32]) {
            let off = (at - self.base as u64) as usize;
            assert!(off + 4 * words.len() <= self.len);
            // SAFETY: the range lies in this mapping (checked above); the thread's JIT write
            // protection is off only for the copy, and no translated code runs on this thread
            // meanwhile (compiles happen in the dispatcher, between runs of translated code).
            unsafe {
                pthread_jit_write_protect_np(0);
                std::ptr::copy_nonoverlapping(
                    words.as_ptr() as *const u8,
                    self.base.add(off),
                    4 * words.len(),
                );
                pthread_jit_write_protect_np(1);
                sys_icache_invalidate(self.base.add(off) as *mut c_void, 4 * words.len());
            }
        }

        /// Make the word at `site` a `b` to `to`.
        pub fn patch_branch(&mut self, site: u64, to: u64) {
            if let Some(w) = super::Asm::branch_word(site, to) {
                self.write(site, &[w]);
            }
        }
    }

    impl Drop for Code {
        fn drop(&mut self) {
            // SAFETY: the mapping this value made; no code in it runs once it is dropped (the
            // translator drops the tier only between runs).
            unsafe {
                libc::munmap(self.base as *mut c_void, self.len);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    #[test]
    fn the_tier_builds() {
        assert!(super::PinTier::new().is_some());
    }
}
