//! Cranelift IR emission for one translated block.
//!
//! The emitted function has the `tail` calling convention and the signature
//! `fn(ctx, regs, budget, ccen, map, arena) -> i64` (an exit code, `ctx.rs`): the chain state
//! travels in registers from block to block and is stored to `ctx` only at exits and before
//! helper calls; after a call every piece of it is derived again from `ctx` (whose address is a
//! constant), so none is live across a call and no block saves callee-saved registers for it
//! (`docs/translator.md`, "Chain state"). Registers live in
//! `Regs` and are read and written through `regs`; Cranelift's alias analysis forwards stores to
//! later loads within the block. ASTAT is kept lazily: a flag is read from the entry value of
//! ASTAT only when an instruction needs it, a flag an instruction writes is an SSA value, and
//! the word is rebuilt and stored only at block exits and around helper calls, so flags no
//! later instruction reads are never computed (dead-code elimination removes them).
//!
//! Memory goes through the `h_load`/`h_store` helpers (the interpreter's `load`/`store`, hence
//! the bus, the CPLBs, the core MMRs and the hooks); operations without a compiled form go
//! through `h_slow` (the interpreter's `exec_insn`). `CYCLES` advances one per instruction while
//! `SYSCFG.CCEN` is set, as the interpreter counts it, from a base loaded at block entry (and
//! after every slow call, which may write `CYCLES`).

use std::mem::offset_of;

use cpu_api::Regs;
use cranelift_codegen::ir::condcodes::IntCC;
use cranelift_codegen::ir::{
    types, Block, Endianness, InstBuilder, MemFlagsData, SigRef, SourceLoc, Value,
};
use cranelift_frontend::{FunctionBuilder, Variable};

use super::ctx::{
    Ctx, Decoded, EXIT_BUDGET, EXIT_EVENT, EXIT_EXC, EXIT_HALT, EXIT_IDLE, EXIT_OK, EXIT_STOP,
    STOP_MMR, ST_BRANCH, ST_EXC, ST_EXIT, ST_IDLE, ST_MMR, TABLE_MASK,
};
use super::helpers;
use super::map;
use super::plan::{
    AddrPlan, AluOp, BitKind, CmpKind, Count, Loc, Opnd, Plan, Post, ShiftKind, SysReg, Tgt,
};
use crate::interp::alu::{AC0, AC0_COPY, AC1, AN, AQ, AV0, AV0S, AV1, AV1S, AZ, CC, V, VS, V_COPY};

mod mac;
use crate::interp::cec::{ALWAYS_ENABLED, DISABLE, LEVEL_IVHW};

/// The emitter phases `EMU_XY_IRSTATS` counts IR instructions and host bytes by (as source
/// locations on the instructions; diagnostics only).
pub mod tag {
    pub const N: usize = 16;
    pub const NAMES: [&str; N] = [
        "untagged", "entry", "op", "flags", "probe", "inpage", "memcall", "exc", "status",
        "slowop", "loop", "stop", "chain", "event", "hook", "short",
    ];
    pub const ENTRY: u32 = 1;
    pub const OP: u32 = 2;
    pub const FLAGS: u32 = 3;
    pub const PROBE: u32 = 4;
    pub const INPAGE: u32 = 5;
    pub const MEMCALL: u32 = 6;
    pub const EXC: u32 = 7;
    pub const STATUS: u32 = 8;
    pub const SLOWOP: u32 = 9;
    pub const LOOP: u32 = 10;
    pub const STOP: u32 = 11;
    pub const CHAIN: u32 = 12;
    pub const EVENT: u32 = 13;
    pub const HOOK: u32 = 14;
    pub const SHORT: u32 = 15;

    /// The counter index of a source location's bits (anything else is untagged).
    pub fn index(bits: u32) -> usize {
        if (bits as usize) < N {
            bits as usize
        } else {
            0
        }
    }
}

const I32: types::Type = types::I32;
const I64: types::Type = types::I64;

/// Addresses and signatures the emitter calls into.
pub struct Env {
    pub h_load: usize,
    pub h_store: usize,
    pub h_slow: usize,
    /// `h_entry` (the `func_entry` hook); called with the slow path's signature.
    pub h_entry: usize,
    /// `h_mac`, with `sig_mac`.
    pub h_mac: usize,
    /// `h_sys` (RTI, RAISE), with `sig_entry`.
    pub h_sys: usize,
    /// `timed::h_fetch` (the timed translator's fetch check), with `sig_slow`.
    pub h_fetch: usize,
    pub sig_load: SigRef,
    pub sig_store: SigRef,
    pub sig_slow: SigRef,
    /// `h_entry`'s: the slow path's with a 32-bit second argument.
    pub sig_entry: SigRef,
    pub sig_mac: SigRef,
    pub sig_block: SigRef,
    pub table: usize,
    /// The address of the run context (`Translator::ctx`, boxed, never moved).
    pub ctx: usize,
    /// Flat-memory mode: `CYCLES` does not count.
    pub flat: bool,
    /// `EMU_XY_EV_NEG`: no inline pending-event test (negative control only).
    pub ev_neg: bool,
    /// `EMU_XY_CHAIN_NEG=spill`: no budget store before a helper call (negative control only).
    pub spill_neg: bool,
    /// Self-nesting is modelled: the inline pending test always leaves (the dispatcher decides
    /// with SYSCFG.SNEN, `Interp::pending_event`).
    pub self_nest: bool,
    /// `EMU_XY_IRSTATS`: tag instructions with their emitter phase ([`tag`]).
    pub tag: bool,
}

/// What the emitter needs to know about the block.
pub struct BlockInfo<'a> {
    /// The block's id (`u64`: a patch slot of the code cache, `codecache.rs`).
    pub id: u64,
    pub start: u32,
    pub insns: &'a [Decoded],
    pub plans: &'a [Plan],
    /// Address of the cell for the fall-through successor and for the static branch target.
    pub cell_next: usize,
    pub cell_target: usize,
    /// Ends at a known loop bottom.
    pub bottom: bool,
    /// May chain through its cells (supervisor mode). A single-instruction block's cells link
    /// only to single-instruction blocks, so a budget tail runs as one chain of them, each
    /// checking the budget at its entry.
    pub chain: bool,
    /// May chain through the table of full blocks at a dynamic target (supervisor mode, not a
    /// single-instruction block).
    pub table: bool,
    /// The `func_entry` hook is installed: a `CALL` reports its target through `h_entry`.
    pub func_entry: bool,
    /// Address of the block's execution counter (`BlockData::heat`), 0 for none: the prologue
    /// decrements it (`EMU_XY_TOP`'s execution counts).
    pub heat: usize,
    /// The timed translator's costs for the block (`translate::timed`): the budget then counts
    /// cycles and instructions together and CYCLES advances by the costs; `None` counts one
    /// cycle per instruction.
    pub charge: Option<&'a crate::timing::Timeline>,
    /// The timed translator's fetch check (`timed::FetchCheck`): the address of the block's
    /// counts as last seen, one per 32-byte line, 0 for no check; and each line's set.
    pub fetch: usize,
    pub fetch_sets: &'a [u16],
}

const NF: usize = 12;
const F_AZ: usize = 0;
const F_AN: usize = 1;
const F_AC0: usize = 2;
/// AC1: written by the dual 16-bit vector add/subtract (`Plan::AddSubVec16`) and the slow path.
const F_AC1: usize = 3;
const F_V: usize = 4;
const F_CC: usize = 5;
const F_VS: usize = 6;
/// AQ: written by `AQ = CC` and its forms (`Plan::AqFromCc`); DIVS and DIVQ are slow.
const F_AQ: usize = 7;
/// AV0, AV0S, AV1, AV1S: written by the inline MAC rows (`emit::mac`); AVnS is sticky.
const F_AV0: usize = 8;
const F_AV0S: usize = 9;
const F_AV1: usize = 10;
const F_AV1S: usize = 11;
const F_BIT: [u32; NF] = [0, 1, 12, 13, 24, 5, 25, 6, 16, 17, 18, 19];
/// An accumulator's 40 bits.
const ACC_BITS: i64 = 0xff_ffff_ffff;
const F_MASK: [u32; NF] = [
    AZ,
    AN,
    AC0 | AC0_COPY,
    AC1,
    V | V_COPY,
    CC,
    VS,
    AQ,
    AV0,
    AV0S,
    AV1,
    AV1S,
];
const F_COPY: [u32; NF] = [0, 0, AC0_COPY, 0, V_COPY, 0, 0, 0, 0, 0, 0, 0];

/// The lazy flags. Each is an SSA variable, so that after a memory helper's call the slow
/// path can define it again from the ASTAT the call left (the flags were written there before
/// it) and nothing the hot path computed is live across the call.
struct Flags {
    vars: [Variable; NF],
    /// The flags (bit `f` for `F_*`) with a value in `vars`.
    have: u32,
    written: u32,
}

/// The block's fixed state, as variables of the SSA builder: defined from the block arguments
/// at entry and again from memory after every helper call ([`Emitter::after_call`]), so a use
/// after a call's join sees a phi of the two and nothing lives across a call.
#[derive(Clone, Copy)]
struct State {
    ctx: Variable,
    regs: Variable,
    /// The budget at the block's entry, before its instructions are charged.
    budget: Variable,
    ccen: Variable,
    map: Variable,
    arena: Variable,
    /// CYCLES at the entry (or after the last slow call): `cyc_at` adds CCEN per instruction.
    cyc0: Variable,
    /// ASTAT as loaded at entry (or after a slow call): unwritten flags are read from it.
    astat: Variable,
}

/// The successor of a block as the end-of-block code sees it.
enum Next {
    Static(u32),
    Dynamic(Value),
}

pub struct Emitter<'a, 'b> {
    b: &'b mut FunctionBuilder<'a>,
    env: &'b Env,
    info: &'b BlockInfo<'b>,
    st: State,
    cyc_base: usize,
    flags: Flags,
    cur: usize,
    /// Some access of the current instruction returned a status that may ask for an exit after
    /// the instruction: the OR of them all is `pend`'s value.
    status: bool,
    /// The OR of the current instruction's access statuses, a variable so that a later access's
    /// slow path can carry it across its call in `Ctx::spill`.
    pend: Variable,
    /// Inside a native bundle: the registers a slot writes, by `Regs` offset, with their value
    /// before the bundle once the bundle has written them (loaded just before the first write,
    /// [`Self::st`], or before a helper that may write them, [`Self::snap_all`]). Reads of a
    /// written location see the old value; others read the register, which still holds it, so
    /// no old value is loaded or kept across a later slot's helper call without a use. A
    /// write the decoder's write set did not name captures the old value first (`store_loc`).
    snap: Option<Vec<(u32, Option<Value>)>>,
    cycles_adjacent: bool,
    /// The block ends in a `CALL` whose `func_entry` report `end_block` makes.
    entry: bool,
    /// ASTAT and CYCLES for the block's end are already stored (before a conditional branch's
    /// split, [`Self::branch_on`]).
    end_stored: bool,
    /// The function's one exception exit after a memory helper ([`Self::exc_exit_block`]),
    /// once made; sealed at the end.
    exc_shared: Option<Block>,
    /// While the end of the block is emitted: whether this arm leaves by the last
    /// instruction's change of flow (its exit cost, `timing::Timeline`).
    arm: Option<bool>,
    /// CYCLES for the block's end was stored before a conditional branch's split (with no
    /// exit cost to add per arm).
    cyc_stored: bool,
}

fn mf() -> MemFlagsData {
    MemFlagsData::trusted()
}

/// Guest RAM through a TLB entry: little-endian (the guest's order on any host), possibly
/// unaligned on the host (the guest access is aligned, the window's base need not be), and
/// never trapping (the entry's page lies inside a live window).
fn host_mf() -> MemFlagsData {
    MemFlagsData::new()
        .with_notrap()
        .with_endianness(Endianness::Little)
}

impl<'a, 'b> Emitter<'a, 'b> {
    /// Emit the whole function body into `b` (a fresh function with the block signature).
    pub fn emit(b: &'b mut FunctionBuilder<'a>, env: &'b Env, info: &'b BlockInfo<'b>) {
        if env.tag {
            b.func.params.ensure_base_srcloc(SourceLoc::new(0));
            b.set_srcloc(SourceLoc::new(tag::ENTRY));
        }
        let entry = b.create_block();
        b.append_block_params_for_function_params(entry);
        b.switch_to_block(entry);
        b.seal_block(entry);
        let params = b.block_params(entry).to_vec();
        let st = State {
            ctx: b.declare_var(I64),
            regs: b.declare_var(I64),
            budget: b.declare_var(I64),
            ccen: b.declare_var(I64),
            map: b.declare_var(I64),
            arena: b.declare_var(I64),
            cyc0: b.declare_var(I64),
            astat: b.declare_var(I32),
        };
        for (v, p) in [st.ctx, st.regs, st.budget, st.ccen, st.map, st.arena]
            .into_iter()
            .zip(params.iter().copied())
        {
            b.def_var(v, p);
        }
        let (ctx, regs, budget0) = (params[0], params[1], params[2]);
        let len = info.insns.len();
        // With the timed translator a block runs on any cycle left, past the budget by less
        // than its cost (`timed.rs`: no budget tails, every block priced whole).
        let need = match info.charge {
            Some(_) => super::timed::UNIT,
            None => len as i64,
        };

        let enough = b
            .ins()
            .icmp_imm_s(IntCC::SignedGreaterThanOrEqual, budget0, need);
        let body = b.create_block();
        let short = b.create_block();
        b.ins().brif(enough, body, &[], short, &[]);
        b.seal_block(body);
        b.seal_block(short);
        b.set_cold_block(short);

        b.switch_to_block(short);
        if env.tag {
            b.set_srcloc(SourceLoc::new(tag::SHORT));
        }
        let start = b.ins().iconst(I32, i64::from(info.start));
        b.ins()
            .store(mf(), start, regs, offset_of!(Regs, pc) as i32);
        b.ins()
            .store(mf(), budget0, ctx, offset_of!(Ctx, budget) as i32);
        let code = b.ins().iconst(I64, EXIT_BUDGET);
        b.ins().return_(&[code]);

        b.switch_to_block(body);
        if env.tag {
            b.set_srcloc(SourceLoc::new(tag::ENTRY));
        }
        if info.heat != 0 {
            // The execution counter: no exit, no guest-visible effect.
            let at = b.ins().iconst(I64, info.heat as i64);
            let h = b.ins().load(I64, mf(), at, 0);
            let h = b.ins().iadd_imm_s(h, -1);
            b.ins().store(mf(), h, at, 0);
        }
        let cycles_adjacent = offset_of!(Regs, cycles2) == offset_of!(Regs, cycles) + 4;
        let astat_in = b
            .ins()
            .load(I32, mf(), regs, offset_of!(Regs, astat) as i32);
        b.def_var(st.astat, astat_in);
        let flag_vars = [(); NF].map(|_| b.declare_var(I32));
        let pend = b.declare_var(I64);
        let mut e = Emitter {
            b,
            env,
            info,
            st,
            cyc_base: 0,
            flags: Flags {
                vars: flag_vars,
                have: 0,
                written: 0,
            },
            cur: 0,
            status: false,
            pend,
            snap: None,
            cycles_adjacent,
            entry: false,
            end_stored: false,
            exc_shared: None,
            arm: None,
            cyc_stored: false,
        };
        let c = e.load_cycles();
        e.b.def_var(st.cyc0, c);
        if info.fetch != 0 {
            e.fetch_check();
        }
        for i in 0..info.insns.len() {
            e.cur = i;
            e.status = false;
            e.tag(tag::OP);
            e.insn(i);
        }
        if let Some(x) = e.exc_shared {
            e.fill_exc_exit(x);
        }
    }

    /// The timed translator's fetch check at the block's entry (`timed::FetchCheck`): when a
    /// set the block's lines map to has changed since the block last fetched, `h_fetch` prices
    /// the fetch (its cost off the budget and onto CYCLES, as a memory helper's).
    fn fetch_check(&mut self) {
        let old = self.tag(tag::ENTRY);
        let ctx = self.ctx();
        let gens = self
            .b
            .ins()
            .load(I64, mf(), ctx, offset_of!(Ctx, icgen) as i32);
        let seen = self.c64(self.info.fetch as i64);
        let mut ne: Option<Value> = None;
        for k in 0..self.info.fetch_sets.len() {
            // The line's slot as last seen, then that slot's count against the one seen.
            let slot = self.b.ins().load(I64, mf(), seen, 16 * k as i32);
            let off = self.b.ins().ishl_imm_s(slot, 3);
            let at = self.b.ins().iadd(gens, off);
            let g = self.b.ins().load(I64, mf(), at, 0);
            let s = self.b.ins().load(I64, mf(), seen, 16 * k as i32 + 8);
            let d = self.b.ins().bxor(g, s);
            ne = Some(match ne {
                None => d,
                Some(a) => self.b.ins().bor(a, d),
            });
        }
        let Some(ne) = ne else {
            self.untag(old);
            return;
        };
        let call = self.b.create_block();
        let cont = self.b.create_block();
        self.b.ins().brif(ne, call, &[], cont, &[]);
        self.b.seal_block(call);
        self.b.set_cold_block(call);
        self.b.switch_to_block(call);
        self.spill_budget(0);
        let f = self.c64(self.env.h_fetch as i64);
        let id = self.c64(self.info.id as i64);
        let z = self.c32(0);
        let ctx = self.ctx();
        self.b
            .ins()
            .call_indirect(self.env.sig_slow, f, &[ctx, id, z]);
        // Nothing of the block has run: the chain state and CYCLES' base from memory.
        self.reload_chain(0);
        let c = self.load_cycles();
        self.b.def_var(self.st.cyc0, c);
        self.b.ins().jump(cont, &[]);
        self.b.seal_block(cont);
        self.b.switch_to_block(cont);
        self.untag(old);
    }

    // ---- the chain state -----------------------------------------------------------------

    fn ctx(&mut self) -> Value {
        self.b.use_var(self.st.ctx)
    }

    fn regs(&mut self) -> Value {
        self.b.use_var(self.st.regs)
    }

    /// The budget at the block's entry.
    fn budget0(&mut self) -> Value {
        self.b.use_var(self.st.budget)
    }

    /// CCEN as an `I64` 0 or 1 (0 in the flat-memory mode, where CYCLES does not count).
    fn ccen(&mut self) -> Value {
        if self.env.flat {
            self.b.ins().iconst(I64, 0)
        } else {
            self.b.use_var(self.st.ccen)
        }
    }

    fn astat_in(&mut self) -> Value {
        self.b.use_var(self.st.astat)
    }

    /// The budget after the first `done` instructions of this block.
    fn budget_after(&mut self, done: usize) -> Value {
        let b0 = self.budget0();
        let k = self.units(done);
        self.add_k(b0, -k)
    }

    /// What the first `done` instructions take from the budget: `done`, or with the timed
    /// translator's costs their cycles in units of `timed::UNIT` plus `done`.
    fn units(&self, done: usize) -> i64 {
        match self.info.charge {
            Some(t) => {
                let entry = if done > 0 { t.entry_ticks as i64 } else { 0 };
                super::timed::UNIT * t.upto(done) as i64 + super::timed::TICK * entry + done as i64
            }
            None => done as i64,
        }
    }

    /// The cycles of the first `done` instructions (CYCLES' count from the block's start).
    fn cycles_of(&self, done: usize) -> i64 {
        match self.info.charge {
            Some(t) => t.upto(done) as i64,
            None => done as i64,
        }
    }

    /// The exit cost in cycles of instruction `i` leaving the block on the current arm, with
    /// BPEN off and on: the last instruction's change of flow, taken or not
    /// (`Timeline::exit`); `None` for no cost.
    fn exit_pair(&self, i: usize) -> Option<(i64, i64)> {
        match (self.info.charge, self.arm) {
            (Some(t), Some(taken)) if i + 1 == self.info.insns.len() => {
                let p = (t.exit(false, taken) as i64, t.exit(true, taken) as i64);
                (p != (0, 0)).then_some(p)
            }
            _ => None,
        }
    }

    /// [`Self::exit_pair`] as an `I64`: a constant, or BPEN's choice (`Ctx::bp`). A taken exit
    /// through a branch the BP table does not hold costs as with BPEN clear (the block's fetch
    /// check's BP word, `timed::FetchCheck`).
    fn exit_value(&mut self, i: usize) -> Option<Value> {
        let (off, on) = self.exit_pair(i)?;
        if off == on {
            return Some(self.c64(off));
        }
        let c = self.ctx();
        let mut bp = self.b.ins().load(I64, mf(), c, offset_of!(Ctx, bp) as i32);
        if let (Some(true), Some(o)) =
            (self.arm, super::timed::bp_miss_offset(self.info.fetch_sets))
        {
            let seen = self.c64(self.info.fetch as i64);
            let miss = self.b.ins().load(I64, mf(), seen, o);
            let held = self.b.ins().bxor_imm_u(miss, 1);
            bp = self.b.ins().band(bp, held);
        }
        let a = self.c64(on);
        let b = self.c64(off);
        Some(self.b.ins().select(bp, a, b))
    }

    /// `nb` less exit cost `x` (cycles) in budget units.
    fn less_units(&mut self, nb: Value, x: Option<Value>) -> Value {
        match x {
            None => nb,
            Some(x) => {
                let u = self
                    .b
                    .ins()
                    .ishl_imm_s(x, i64::from(super::timed::UNIT.trailing_zeros()));
                self.b.ins().isub(nb, u)
            }
        }
    }

    /// `nb` less the current arm's exit cost (that of the last instruction).
    fn less_exit(&mut self, nb: Value) -> Value {
        let x = self.exit_value(self.info.insns.len() - 1);
        self.less_units(nb, x)
    }

    /// `v + k`, with no instruction for 0 (`opt_level = none` folds nothing).
    fn add_k(&mut self, v: Value, k: i64) -> Value {
        if k == 0 {
            v
        } else {
            self.b.ins().iadd_imm_s(v, k)
        }
    }

    /// `ccen * k` for CCEN (0 or 1) and `k > 0`, with no multiply for 1.
    fn ccen_times(&mut self, ccen: Value, k: i64) -> Value {
        if k == 1 {
            ccen
        } else {
            self.b.ins().imul_imm_s(ccen, k)
        }
    }

    /// Store the budget before instruction `i` to `ctx.budget` for a helper call by it: the
    /// helper's progress (`Ctx::progress`) and the value [`Self::after_call`] reloads.
    fn spill_budget(&mut self, i: usize) {
        if self.env.spill_neg {
            return;
        }
        let v = self.budget_after(i);
        let c = self.ctx();
        self.b
            .ins()
            .store(mf(), v, c, offset_of!(Ctx, budget) as i32);
    }

    /// After a helper call by instruction `i` that [`Self::spill_budget`] and the CYCLES store
    /// preceded: derive the whole chain state again from memory, the context's address being
    /// a constant. The values are those before the call (a helper changes none of them except
    /// `ctx.map`, which the slow path and an MMR store may re-select), so this only moves
    /// their home; the SSA builder merges them with the other paths' values at the next join.
    /// `slow`: the call was the slow path, which may have written ASTAT and CYCLES; their new
    /// values are taken as the base (the caller sets `cyc_base`).
    fn after_call(&mut self, i: usize, slow: bool) {
        let (regs, ccen, _) = self.reload_chain(i);
        let astat = self
            .b
            .ins()
            .load(I32, mf(), regs, offset_of!(Regs, astat) as i32);
        self.b.def_var(self.st.astat, astat);
        if !slow {
            let old = self.tag(tag::FLAGS);
            self.refresh_flags(astat);
            self.untag(old);
        }
        // CYCLES was stored as `cyc_at(i)` before the call: the base it was counted from.
        let c = self.load_cycles();
        let k = self.cycles_of(i + 1) - self.cycles_of(self.cyc_base);
        let c0 = if slow || k == 0 || self.env.flat {
            c
        } else {
            let d = self.ccen_times(ccen, k);
            self.b.ins().isub(c, d)
        };
        self.b.def_var(self.st.cyc0, c0);
    }

    /// The chain state but CYCLES and ASTAT, from memory, after a call that `spill_budget(i)`
    /// preceded; returns the new `regs`, `ccen` and the budget as stored (before `i`).
    fn reload_chain(&mut self, i: usize) -> (Value, Value, Value) {
        let ctx = self.b.ins().iconst(I64, self.env.ctx as i64);
        self.b.def_var(self.st.ctx, ctx);
        let ld = |e: &mut Self, off: usize| e.b.ins().load(I64, mf(), ctx, off as i32);
        let regs = ld(self, offset_of!(Ctx, regs));
        self.b.def_var(self.st.regs, regs);
        let ccen = ld(self, offset_of!(Ctx, ccen));
        self.b.def_var(self.st.ccen, ccen);
        let map = ld(self, offset_of!(Ctx, map));
        self.b.def_var(self.st.map, map);
        let arena = ld(self, offset_of!(Ctx, arena));
        self.b.def_var(self.st.arena, arena);
        let b = ld(self, offset_of!(Ctx, budget));
        let k = self.units(i);
        let b0 = self.add_k(b, k);
        self.b.def_var(self.st.budget, b0);
        (regs, ccen, b)
    }

    // ---- small helpers -------------------------------------------------------------------

    /// Tag the instructions emitted from here with phase `t` (`EMU_XY_IRSTATS`); returns the
    /// previous tag for [`Self::untag`].
    fn tag(&mut self, t: u32) -> SourceLoc {
        let old = self.b.srcloc();
        if self.env.tag {
            self.b.set_srcloc(SourceLoc::new(t));
        }
        old
    }

    fn untag(&mut self, old: SourceLoc) {
        if self.env.tag {
            self.b.set_srcloc(old);
        }
    }

    /// Load a guest register field at `Regs` offset `off`. Every guest-register access of
    /// the instruction emitters goes through `ld`/`st` (the cycles, PC, ASTAT, IMASK and
    /// hardware-loop LB/LT accesses stay direct): one place to change if registers are ever
    /// held in SSA values (measured as not yet worth it).
    fn ld(&mut self, ty: types::Type, off: i32) -> Value {
        let r = self.regs();
        self.b.ins().load(ty, mf(), r, off)
    }

    /// Store `v` to the guest register field at `Regs` offset `off`.
    fn st(&mut self, v: Value, off: i32) {
        if let Some(k) = self
            .snap
            .as_ref()
            .and_then(|s| s.iter().position(|e| e.0 as i32 == off && e.1.is_none()))
        {
            let old = self.ld(I32, off);
            if let Some(s) = self.snap.as_mut() {
                s[k].1 = Some(old);
            }
        }
        let r = self.regs();
        self.b.ins().store(mf(), v, r, off);
    }

    /// Inside a bundle, before a helper that may write registers: every old value, now.
    fn snap_all(&mut self) {
        let Some(s) = self.snap.take() else { return };
        let s = s
            .into_iter()
            .map(|(o, v)| (o, Some(v.unwrap_or_else(|| self.ld(I32, o as i32)))))
            .collect();
        self.snap = Some(s);
    }

    /// Store `v` to the `Ctx` field at offset `off`.
    fn st_ctx(&mut self, v: Value, off: usize) {
        let c = self.ctx();
        self.b.ins().store(mf(), v, c, off as i32);
    }

    fn c32(&mut self, v: u32) -> Value {
        self.b.ins().iconst(I32, i64::from(v))
    }

    fn c64(&mut self, v: i64) -> Value {
        self.b.ins().iconst(I64, v)
    }

    fn bool32(&mut self, v: Value) -> Value {
        self.b.ins().uextend(I32, v)
    }

    fn load_cycles(&mut self) -> Value {
        if self.cycles_adjacent {
            self.ld(I64, offset_of!(Regs, cycles) as i32)
        } else {
            let lo = self.ld(I32, offset_of!(Regs, cycles) as i32);
            let hi = self.ld(I32, offset_of!(Regs, cycles2) as i32);
            let lo = self.b.ins().uextend(I64, lo);
            let hi = self.b.ins().uextend(I64, hi);
            let hi = self.b.ins().ishl_imm_s(hi, 32);
            self.b.ins().bor(lo, hi)
        }
    }

    fn store_cycles(&mut self, v: Value) {
        if self.cycles_adjacent {
            self.st(v, offset_of!(Regs, cycles) as i32);
        } else {
            let lo = self.b.ins().ireduce(I32, v);
            let hi = self.b.ins().ushr_imm_s(v, 32);
            let hi = self.b.ins().ireduce(I32, hi);
            self.st(lo, offset_of!(Regs, cycles) as i32);
            self.st(hi, offset_of!(Regs, cycles2) as i32);
        }
    }

    /// CYCLES after instruction `i` has been counted.
    fn cyc_at(&mut self, i: usize) -> Value {
        let k = self.cycles_of(i + 1) - self.cycles_of(self.cyc_base);
        let cyc0 = self.b.use_var(self.st.cyc0);
        if k == 0 || self.env.flat {
            return cyc0;
        }
        let ccen = self.ccen();
        let d = self.ccen_times(ccen, k);
        self.b.ins().iadd(cyc0, d)
    }

    fn store_cyc_at(&mut self, i: usize) {
        let v = self.cyc_at(i);
        self.store_cycles(v);
    }

    /// CYCLES after instruction `i` as an exit of the current arm leaves it: with the exit
    /// cost of the block's last change of flow (`exit_cycles`).
    fn store_cyc_exit(&mut self, i: usize) {
        let v = self.cyc_at(i);
        let x = if self.env.flat {
            None
        } else {
            self.exit_value(i)
        };
        let v = match x {
            None => v,
            Some(x) => {
                let ccen = self.ccen();
                let d = self.b.ins().imul(ccen, x);
                self.b.ins().iadd(v, d)
            }
        };
        self.store_cycles(v);
    }

    fn store_pc(&mut self, pc: Value) {
        self.st(pc, offset_of!(Regs, pc) as i32);
    }

    fn store_pc_const(&mut self, pc: u32) {
        let v = self.c32(pc);
        self.store_pc(v);
    }

    /// `ctx.budget` for an exit after `completed` instructions of this block (the dispatcher
    /// counts the executed instructions from it).
    fn account(&mut self, completed: usize) {
        let bu = self.budget_after(completed);
        let bu = if completed == 0 {
            bu
        } else {
            let x = self.exit_value(completed - 1);
            self.less_units(bu, x)
        };
        self.st_ctx(bu, offset_of!(Ctx, budget));
    }

    fn ret(&mut self, code: i64) {
        let c = self.c64(code);
        self.b.ins().return_(&[c]);
    }

    // ---- registers ------------------------------------------------------------------------

    /// The register at `l` as the slots of a bundle before this one left it ([`Self::load_loc`]
    /// reads it as it was before the bundle).
    fn load_now(&mut self, l: Loc) -> Value {
        match l {
            Loc::Off(o) => self.ld(I32, o as i32),
            _ => self.load_loc(l),
        }
    }

    fn load_loc(&mut self, l: Loc) -> Value {
        match l {
            Loc::Off(o) => {
                if let Some(v) = self.snapped(o) {
                    return v;
                }
                self.ld(I32, o as i32)
            }
            Loc::AccW(n) => {
                let a = self.load_acc(n);
                self.b.ins().ireduce(I32, a)
            }
            Loc::AccX(n) => {
                // Sign-extended, as `Interp::rreg` (PRM p. 8-64, MvRegToReg).
                let a = self.load_acc(n);
                let x = self.b.ins().ushr_imm_s(a, 32);
                let x = self.b.ins().ireduce(I32, x);
                let x = self.b.ins().ishl_imm_s(x, 24);
                self.b.ins().sshr_imm_s(x, 24)
            }
        }
    }

    fn acc_off(n: u8) -> i32 {
        if n == 0 {
            offset_of!(Regs, a0) as i32
        } else {
            offset_of!(Regs, a1) as i32
        }
    }

    fn load_acc(&mut self, n: u8) -> Value {
        self.ld(I64, Self::acc_off(n))
    }

    fn snapped(&self, o: u32) -> Option<Value> {
        let s = self.snap.as_ref()?;
        s.iter().find(|e| e.0 == o).and_then(|e| e.1)
    }

    fn store_loc(&mut self, l: Loc, v: Value) {
        match l {
            Loc::Off(o) => {
                if self
                    .snap
                    .as_ref()
                    .is_some_and(|s| s.iter().all(|e| e.0 != o))
                {
                    // A write the decoder's write set did not name: keep the old value now.
                    let old = self.ld(I32, o as i32);
                    if let Some(s) = self.snap.as_mut() {
                        s.push((o, Some(old)));
                    }
                }
                self.st(v, o as i32);
            }
            Loc::AccW(n) => {
                let a = self.load_acc(n);
                let a = self.b.ins().band_imm_s(a, 0xff_0000_0000);
                let v = self.b.ins().uextend(I64, v);
                let a = self.b.ins().bor(a, v);
                self.st(a, Self::acc_off(n));
            }
            Loc::AccX(n) => {
                let a = self.load_acc(n);
                let a = self.b.ins().band_imm_s(a, 0xffff_ffff);
                let v = self.b.ins().band_imm_s(v, 0xff);
                let v = self.b.ins().uextend(I64, v);
                let v = self.b.ins().ishl_imm_s(v, 32);
                let a = self.b.ins().bor(a, v);
                self.st(a, Self::acc_off(n));
            }
        }
    }

    /// Operand value: halves and bytes extracted, immediates as constants.
    fn rd(&mut self, o: Opnd) -> Value {
        match o {
            Opnd::Reg(l) => self.load_loc(l),
            Opnd::Lo(l) => {
                let v = self.load_loc(l);
                self.b.ins().band_imm_s(v, 0xffff)
            }
            Opnd::Hi(l) => {
                let v = self.load_loc(l);
                self.b.ins().ushr_imm_s(v, 16)
            }
            Opnd::Byte(l) => {
                let v = self.load_loc(l);
                self.b.ins().band_imm_s(v, 0xff)
            }
            Opnd::Imm(v) => self.c32(v),
        }
    }

    fn wr(&mut self, o: Opnd, v: Value) {
        match o {
            Opnd::Reg(l) => self.store_loc(l, v),
            // The other half as it is now: another slot of the bundle may have written it.
            Opnd::Lo(l) => {
                let cur = self.load_now(l);
                let cur = self.b.ins().band_imm_s(cur, 0xffff_0000);
                let v = self.b.ins().band_imm_s(v, 0xffff);
                let r = self.b.ins().bor(cur, v);
                self.store_loc(l, r);
            }
            Opnd::Hi(l) => {
                let cur = self.load_now(l);
                let cur = self.b.ins().band_imm_s(cur, 0xffff);
                let v = self.b.ins().ishl_imm_s(v, 16);
                let r = self.b.ins().bor(cur, v);
                self.store_loc(l, r);
            }
            Opnd::Byte(_) | Opnd::Imm(_) => {}
        }
    }

    // ---- flags ----------------------------------------------------------------------------

    fn flag(&mut self, f: usize) -> Value {
        if self.flags.have & (1 << f) != 0 {
            return self.b.use_var(self.flags.vars[f]);
        }
        let a = self.astat_in();
        let v = self.extract_flag(a, f);
        self.b.def_var(self.flags.vars[f], v);
        self.flags.have |= 1 << f;
        v
    }

    fn extract_flag(&mut self, astat: Value, f: usize) -> Value {
        let v = if F_BIT[f] == 0 {
            astat
        } else {
            self.b.ins().ushr_imm_s(astat, i64::from(F_BIT[f]))
        };
        self.b.ins().band_imm_s(v, 1)
    }

    fn set_flag(&mut self, f: usize, v: Value) {
        self.b.def_var(self.flags.vars[f], v);
        self.flags.have |= 1 << f;
        self.flags.written |= F_MASK[f];
    }

    /// After a memory helper's call, which the flags were written to ASTAT for and which
    /// changed none of them: define every flag the block holds again from `astat`, the word
    /// the call left, so the join merges them and none is live across the call.
    fn refresh_flags(&mut self, astat: Value) {
        for f in 0..NF {
            if self.flags.have & (1 << f) != 0 {
                let v = self.extract_flag(astat, f);
                self.b.def_var(self.flags.vars[f], v);
            }
        }
    }

    fn set_flag_bool(&mut self, f: usize, v: Value) {
        let v = self.bool32(v);
        self.set_flag(f, v);
    }

    fn set_flag_const(&mut self, f: usize, v: bool) {
        let c = self.c32(u32::from(v));
        self.set_flag(f, c);
    }

    /// V (and V_COPY), with VS sticky.
    fn set_v(&mut self, v: Value) {
        self.set_flag(F_V, v);
        let vs = self.flag(F_VS);
        let vs = self.b.ins().bor(vs, v);
        self.set_flag(F_VS, vs);
    }

    fn set_v_bool(&mut self, v: Value) {
        let v = self.bool32(v);
        self.set_v(v);
    }

    fn set_zn32(&mut self, r: Value) {
        let z = self.b.ins().icmp_imm_s(IntCC::Equal, r, 0);
        self.set_flag_bool(F_AZ, z);
        let n = self.b.ins().ushr_imm_s(r, 31);
        self.set_flag(F_AN, n);
    }

    /// AZ and AN of the 40-bit image `r`.
    fn set_zn40(&mut self, r: Value) {
        let z = self.b.ins().icmp_imm_s(IntCC::Equal, r, 0);
        self.set_flag_bool(F_AZ, z);
        let n = self.b.ins().ushr_imm_s(r, 39);
        let n = self.b.ins().ireduce(I32, n);
        self.set_flag(F_AN, n);
    }

    fn set_zn16(&mut self, r: Value) {
        let z = self.b.ins().icmp_imm_s(IntCC::Equal, r, 0);
        self.set_flag_bool(F_AZ, z);
        let n = self.b.ins().ushr_imm_s(r, 15);
        let n = self.b.ins().band_imm_s(n, 1);
        self.set_flag(F_AN, n);
    }

    /// Write the flags this block changed back into ASTAT, and take the word as the new
    /// unwritten state: the flags keep their values, and a later flush has nothing to do until a
    /// flag is written again. Only where the store dominates every later use of the flags (the
    /// block's end, before its arms split).
    fn flush_flags_clean(&mut self) {
        if let Some(acc) = self.flush_flags() {
            self.b.def_var(self.st.astat, acc);
            self.flags.written = 0;
        }
    }

    /// Write the flags this block changed back into ASTAT; returns the word stored.
    fn flush_flags(&mut self) -> Option<Value> {
        if self.flags.written == 0 {
            return None;
        }
        let old = self.tag(tag::FLAGS);
        let keep = !self.flags.written;
        let a = self.astat_in();
        let mut acc = self.b.ins().band_imm_s(a, i64::from(keep as i32));
        for f in 0..NF {
            if self.flags.written & F_MASK[f] == 0 {
                continue;
            }
            let v = self.b.use_var(self.flags.vars[f]);
            let s = if F_BIT[f] == 0 {
                v
            } else {
                self.b.ins().ishl_imm_s(v, i64::from(F_BIT[f]))
            };
            acc = self.b.ins().bor(acc, s);
            if F_COPY[f] != 0 {
                let s = self
                    .b
                    .ins()
                    .ishl_imm_s(v, i64::from(F_COPY[f].trailing_zeros()));
                acc = self.b.ins().bor(acc, s);
            }
        }
        self.st(acc, offset_of!(Regs, astat) as i32);
        self.untag(old);
        Some(acc)
    }

    /// Forget the flags (after a slow call, which may have changed ASTAT).
    fn reset_flags(&mut self) {
        let a = self.ld(I32, offset_of!(Regs, astat) as i32);
        self.b.def_var(self.st.astat, a);
        self.flags.have = 0;
        self.flags.written = 0;
    }

    // ---- helper calls ---------------------------------------------------------------------

    /// The page-flag map probe (`map.rs`): branch to `fast` when the mode's map lets an access
    /// of this kind (`write`) hit in `addr`'s page, else to `slow`; returns the page's flags for
    /// [`Self::in_page`]. Emitted on the main path, so the `ctx.map` load it may make dominates
    /// every later access of the block. `fast` keeps this one predecessor (no critical edge, so
    /// no edge block and no extra jump on the hit path) and is sealed here.
    fn map_probe(&mut self, addr: Value, write: bool, fast: Block, slow: Block) -> Value {
        let table = self.b.use_var(self.st.map);
        let idx = self.b.ins().ushr_imm_s(addr, i64::from(map::PAGE_SHIFT));
        let idx = self.b.ins().uextend(I64, idx);
        let at = self.b.ins().iadd(table, idx);
        let flags = self.b.ins().uload8(I32, mf(), at, 0);
        let bit = if write { map::W } else { map::R };
        let hit = if self.info.charge.is_some() && super::timed::EXACT_DATA {
            // The timed translator: a priced page (`map::T`) takes the tag test first.
            let m = self.b.ins().band_imm_s(flags, i64::from(bit | map::T));
            self.b.ins().icmp_imm_s(IntCC::Equal, m, i64::from(bit))
        } else {
            self.b.ins().band_imm_s(flags, i64::from(bit))
        };
        self.b.ins().brif(hit, fast, &[], slow, &[]);
        self.b.seal_block(fast);
        self.b.seal_block(slow);
        self.b.set_cold_block(slow);
        flags
    }

    /// In the probe's cold block: the second chance of `map.rs` (`R_IN`/`W_IN`). Branch to
    /// `hit` (a cold block the caller fills with the same host access as `fast`; sharing `fast`
    /// would put an edge block and a jump on the hit path) when the page's flags let an access
    /// lying wholly in it hit and this one does
    /// (`addr & 0x3ff <= 0x400 - width`; always, for a byte); else continue in a fresh cold
    /// block, which the caller fills with the helper call.
    fn in_page(&mut self, flags: Value, addr: Value, width: u32, write: bool, hit: Block) {
        if self.info.charge.is_some() && super::timed::EXACT_DATA {
            self.tag_test(flags, addr, write, hit);
        }
        let call = self.b.create_block();
        let bit = if write { map::W_IN } else { map::R_IN };
        let has = self.b.ins().band_imm_s(flags, i64::from(bit));
        if width == 1 {
            self.b.ins().brif(has, hit, &[], call, &[]);
        } else {
            let check = self.b.create_block();
            self.b.ins().brif(has, check, &[], call, &[]);
            self.b.seal_block(check);
            self.b.set_cold_block(check);
            self.b.switch_to_block(check);
            let mask = (1i64 << map::PAGE_SHIFT) - 1;
            let off = self.b.ins().band_imm_s(addr, mask);
            let inside = self.b.ins().icmp_imm_s(
                IntCC::UnsignedLessThanOrEqual,
                off,
                (1i64 << map::PAGE_SHIFT) - i64::from(width),
            );
            self.b.ins().brif(inside, hit, &[], call, &[]);
        }
        self.b.seal_block(hit);
        self.b.set_cold_block(hit);
        self.b.seal_block(call);
        self.b.set_cold_block(call);
        self.b.switch_to_block(call);
    }

    /// The timed translator's estimate on a direct access's path (without the data model,
    /// `timed::priced_page`): on a priced page (`map::E`), the recent-line table's slot for the
    /// line (`Ctx::ltab`) tested and set, and EST-DATA-HIT or EST-DATA-MISS off the budget.
    /// CYCLES does not see it until the dispatcher's next entry.
    fn est_charge(&mut self, flags: Value, addr: Value) {
        let Some(t) = self.info.charge.filter(|_| !super::timed::EXACT_DATA) else {
            return;
        };
        let [hit, miss] = t.data_ticks;
        let e = self.b.ins().band_imm_s(flags, i64::from(map::E));
        let ctx = self.ctx();
        let tab = self
            .b
            .ins()
            .load(I64, mf(), ctx, offset_of!(Ctx, ltab) as i32);
        let line = self.b.ins().ushr_imm_s(addr, 5);
        let k = self
            .b
            .ins()
            .band_imm_s(line, (crate::timing::LINES - 1) as i64);
        let k = self.b.ins().uextend(I64, k);
        let off = self.b.ins().ishl_imm_s(k, 2);
        let at = self.b.ins().iadd(tab, off);
        // A page without `E` reads and writes nothing: the slot of line 0 is read, and the
        // write is of what it read.
        let zero = self.c64(0);
        let at = self.b.ins().select(e, at, tab);
        let old = self.b.ins().load(I32, mf(), at, 0);
        let new = self.b.ins().select(e, line, old);
        self.b.ins().store(mf(), new, at, 0);
        let same = self.b.ins().icmp(IntCC::Equal, old, line);
        let h = self.c64(super::timed::TICK * hit as i64);
        let m = self.c64(super::timed::TICK * miss as i64);
        let cost = self.b.ins().select(same, h, m);
        let cost = self.b.ins().select(e, cost, zero);
        let b0 = self.budget0();
        let b = self.b.ins().isub(b0, cost);
        self.b.def_var(self.st.budget, b);
    }

    /// The timed translator's inline hit test of a priced page (`map::T`; `timed.rs`): branch
    /// to `hit` when the data cache's tags hold the line (for a store, dirty) and no fill of it
    /// is in flight, as the model would charge nothing and change nothing; else continue.
    fn tag_test(&mut self, flags: Value, addr: Value, write: bool, hit: Block) {
        let test = self.b.create_block();
        let cont = self.b.create_block();
        let need = i64::from(if write { map::W } else { map::R } | map::T);
        let m = self.b.ins().band_imm_s(flags, need);
        let is_t = self.b.ins().icmp_imm_s(IntCC::Equal, m, need);
        self.b.ins().brif(is_t, test, &[], cont, &[]);
        self.b.seal_block(test);
        self.b.set_cold_block(test);
        self.b.switch_to_block(test);
        let ctx = self.ctx();
        // Block B or A: the context's array entry.
        let blk = self
            .b
            .ins()
            .ushr_imm_s(flags, i64::from(map::B.trailing_zeros()));
        let blk = self.b.ins().band_imm_s(blk, 1);
        let blk = self.b.ins().uextend(I64, blk);
        let slot = self.b.ins().ishl_imm_s(blk, 3);
        let at = self.b.ins().iadd(ctx, slot);
        let tags = self
            .b
            .ins()
            .load(I64, mf(), at, offset_of!(Ctx, dtags) as i32);
        let line = self.b.ins().ushr_imm_s(addr, 5);
        let set = self.b.ins().band_imm_s(line, 255);
        let set = self.b.ins().uextend(I64, set);
        // Two ways of four bytes per set.
        let off = self.b.ins().ishl_imm_s(set, 3);
        let p = self.b.ins().iadd(tags, off);
        let t0 = self.b.ins().load(I32, mf(), p, 0);
        let t1 = self.b.ins().load(I32, mf(), p, 4);
        let m0 = self.b.ins().icmp(IntCC::Equal, t0, line);
        let m1 = self.b.ins().icmp(IntCC::Equal, t1, line);
        let hit_v = self.b.ins().bor(m0, m1);
        let fp = self
            .b
            .ins()
            .load(I64, mf(), ctx, offset_of!(Ctx, dfill) as i32);
        let fill = self.b.ins().load(I32, mf(), fp, 0);
        let nf = self.b.ins().icmp(IntCC::NotEqual, fill, line);
        let mut ok = self.b.ins().band(hit_v, nf);
        if write {
            let dp = self
                .b
                .ins()
                .load(I64, mf(), at, offset_of!(Ctx, ddirty) as i32);
            let way = self.b.ins().uextend(I64, m1);
            let set2 = self.b.ins().ishl_imm_s(set, 1);
            let k = self.b.ins().iadd(set2, way);
            let q = self.b.ins().iadd(dp, k);
            let d = self.b.ins().uload8(I32, mf(), q, 0);
            let dirty = self.b.ins().icmp_imm_s(IntCC::NotEqual, d, 0);
            ok = self.b.ins().band(ok, dirty);
        }
        self.b.ins().brif(ok, hit, &[], cont, &[]);
        self.b.seal_block(cont);
        self.b.set_cold_block(cont);
        self.b.switch_to_block(cont);
    }

    /// The host address of `addr` in the arena (`Ctx::arena`), for an access the map
    /// certified: read on the main path before the probe's branch.
    fn arena_base(&mut self) -> Value {
        self.b.use_var(self.st.arena)
    }

    fn host_addr(&mut self, arena: Value, addr: Value) -> Value {
        let a = self.b.ins().uextend(I64, addr);
        self.b.ins().iadd(arena, a)
    }

    /// A certified load at `arena + addr`.
    fn host_load(&mut self, arena: Value, addr: Value, width: u32) -> Value {
        let host = self.host_addr(arena, addr);
        let hf = host_mf();
        match width {
            1 => self.b.ins().uload8(I32, hf, host, 0),
            2 => self.b.ins().uload16(I32, hf, host, 0),
            _ => self.b.ins().load(I32, hf, host, 0),
        }
    }

    /// A certified store at `arena + addr`.
    fn host_store(&mut self, arena: Value, addr: Value, width: u32, value: Value) {
        let host = self.host_addr(arena, addr);
        let hf = host_mf();
        match width {
            1 => self.b.ins().istore8(hf, value, host, 0),
            2 => self.b.ins().istore16(hf, value, host, 0),
            _ => self.b.ins().store(hf, value, host, 0),
        };
    }

    /// A memory load: through the page-flag map, or the interpreter; returns the value
    /// (status checked, exception path emitted).
    fn mem_load(&mut self, addr: Value, width: u32) -> Value {
        let fast = self.b.create_block();
        let slow = self.b.create_block();
        let inhit = self.b.create_block();
        let join = self.b.create_block();
        let v = self.b.append_block_param(join, I32);
        let st = self.b.append_block_param(join, I64);
        let outer = self.tag(tag::PROBE);
        let arena = self.arena_base();
        let flags = self.map_probe(addr, false, fast, slow);

        self.b.switch_to_block(slow);
        self.tag(tag::INPAGE);
        self.in_page(flags, addr, width, false, inhit);
        self.tag(tag::MEMCALL);
        let (r, sst) = self.mem_call(addr, width, None);
        let sv = self.b.ins().ireduce(I32, r);
        self.b.ins().jump(join, &[sv.into(), sst.into()]);

        for (b, t) in [(inhit, tag::INPAGE), (fast, tag::PROBE)] {
            self.b.switch_to_block(b);
            self.tag(t);
            self.est_charge(flags, addr);
            let fv = self.host_load(arena, addr, width);
            let ok = self.b.ins().iconst(I64, 0);
            self.b.ins().jump(join, &[fv.into(), ok.into()]);
        }

        self.b.seal_block(join);
        self.b.switch_to_block(join);
        self.tag(tag::STATUS);
        self.note_status(st);
        self.untag(outer);
        v
    }

    fn mem_store(&mut self, addr: Value, width: u32, value: Value) {
        let fast = self.b.create_block();
        let slow = self.b.create_block();
        let inhit = self.b.create_block();
        let join = self.b.create_block();
        let st = self.b.append_block_param(join, I64);
        let outer = self.tag(tag::PROBE);
        let arena = self.arena_base();
        let flags = self.map_probe(addr, true, fast, slow);

        self.b.switch_to_block(slow);
        self.tag(tag::INPAGE);
        self.in_page(flags, addr, width, true, inhit);
        self.tag(tag::MEMCALL);
        let (_, sst) = self.mem_call(addr, width, Some(value));
        self.b.ins().jump(join, &[sst.into()]);

        for (b, t) in [(inhit, tag::INPAGE), (fast, tag::PROBE)] {
            self.b.switch_to_block(b);
            self.tag(t);
            self.est_charge(flags, addr);
            self.host_store(arena, addr, width, value);
            let ok = self.b.ins().iconst(I64, 0);
            self.b.ins().jump(join, &[ok.into()]);
        }

        self.b.seal_block(join);
        self.b.switch_to_block(join);
        self.tag(tag::STATUS);
        self.note_status(st);
        self.untag(outer);
    }

    /// The helper call of an access's slow path (`h_load`, or `h_store` of `store`): returns the
    /// helper's result and the status. Before the call, ASTAT, CYCLES and the budget are
    /// stored as they stand before the instruction, which is all an exception exit stores, so
    /// an `ST_EXC` result leaves through the function's one exception exit
    /// ([`Self::exc_exit_block`]) with only the pc to add; the chain state is reloaded after
    /// that test, on the path that continues.
    fn mem_call(&mut self, addr: Value, width: u32, store: Option<Value>) -> (Value, Value) {
        let d = self.info.insns[self.cur];
        let shared = !self.env.spill_neg;
        // ASTAT for the helper's caller-visible state, the exception exit and the flags'
        // definitions after the call (`refresh_flags`).
        self.flush_flags();
        if shared {
            // An earlier access of this instruction that returned `ST_MMR`: an exception now
            // leaves with the stop its exit would have stored. `ctx.stop` is 0 until an
            // exit writes it, so the path that continues puts the 0 back.
            if let Some(st) = self.status() {
                let v = self.stop_with_mmr(st, None);
                self.st_ctx(v, offset_of!(Ctx, stop));
            }
        }
        // The earlier accesses' status crosses the call in memory, as nothing else does.
        if let Some(st) = self.status() {
            self.st_ctx(st, offset_of!(Ctx, spill));
        }
        self.store_cyc_at(self.cur);
        self.spill_budget(self.cur);
        if self.info.charge.is_some() {
            // The instruction's static cost, for the model's access time (`Ctx::own`).
            let own = self.cycles_of(self.cur + 1) - self.cycles_of(self.cur);
            let v = self.c64(own);
            self.st_ctx(v, offset_of!(Ctx, own));
        }
        let pc = self.c32(d.pc);
        let w = self.c32(width);
        let ctx = self.ctx();
        let (r, sst) = match store {
            None => {
                let f = self.c64(self.env.h_load as i64);
                let call = self
                    .b
                    .ins()
                    .call_indirect(self.env.sig_load, f, &[ctx, pc, addr, w]);
                let r = self.b.inst_results(call)[0];
                (r, self.b.ins().ushr_imm_s(r, 32))
            }
            Some(v) => {
                let f = self.c64(self.env.h_store as i64);
                let call =
                    self.b
                        .ins()
                        .call_indirect(self.env.sig_store, f, &[ctx, pc, addr, w, v]);
                let r = self.b.inst_results(call)[0];
                (r, r)
            }
        };
        if shared {
            let old = self.tag(tag::EXC);
            let exc = self.exc_exit_block();
            let is_exc = self.b.ins().icmp_imm_s(IntCC::Equal, sst, ST_EXC);
            let cont = self.b.create_block();
            let pcv = self.c32(d.pc);
            self.b.ins().brif(is_exc, exc, &[pcv.into()], cont, &[]);
            self.b.seal_block(cont);
            self.b.set_cold_block(cont);
            self.b.switch_to_block(cont);
            self.untag(old);
            self.after_call(self.cur, false);
            if self.status {
                let z = self.c64(0);
                self.st_ctx(z, offset_of!(Ctx, stop));
            }
            self.reload_status();
        } else {
            self.after_call(self.cur, false);
            self.reload_status();
            self.exc_branch(sst);
        }
        (r, sst)
    }

    /// The function's exception exit after a memory helper, made on first use and filled by
    /// [`Self::fill_exc_exit`] after the last instruction.
    fn exc_exit_block(&mut self) -> Block {
        if let Some(x) = self.exc_shared {
            return x;
        }
        let x = self.b.create_block();
        self.b.append_block_param(x, I32);
        self.b.set_cold_block(x);
        self.exc_shared = Some(x);
        x
    }

    /// The exception exit's body: the helper recorded the exception, and the slow path stored
    /// everything but `regs.pc` (the block parameter). `ctx` is the embedded constant, as after
    /// any call: nothing live across the call reaches this block.
    fn fill_exc_exit(&mut self, x: Block) {
        self.b.seal_block(x);
        self.b.switch_to_block(x);
        self.tag(tag::EXC);
        let pc = self.b.block_params(x)[0];
        let ctx = self.c64(self.env.ctx as i64);
        let regs = self
            .b
            .ins()
            .load(I64, mf(), ctx, offset_of!(Ctx, regs) as i32);
        self.b
            .ins()
            .store(mf(), pc, regs, offset_of!(Regs, pc) as i32);
        self.ret(EXIT_EXC);
    }

    /// Branch to the exception exit when `st` is `ST_EXC`; continue in a fresh block.
    fn exc_branch(&mut self, st: Value) {
        let old = self.tag(tag::EXC);
        let is_exc = self.b.ins().icmp_imm_s(IntCC::Equal, st, ST_EXC);
        let exc = self.b.create_block();
        let cont = self.b.create_block();
        self.b.ins().brif(is_exc, exc, &[], cont, &[]);
        self.b.seal_block(exc);
        self.b.seal_block(cont);
        self.b.set_cold_block(exc);
        self.b.switch_to_block(exc);
        self.exc_exit_here();
        self.b.switch_to_block(cont);
        self.untag(old);
    }

    /// Remember `st` for the end of the instruction.
    fn note_status(&mut self, st: Value) {
        let v = match self.status() {
            Some(prev) => self.b.ins().bor(prev, st),
            None => st,
        };
        self.b.def_var(self.pend, v);
        self.status = true;
    }

    /// The OR of the current instruction's access statuses so far, if any may ask for an exit.
    fn status(&mut self) -> Option<Value> {
        self.status.then(|| self.b.use_var(self.pend))
    }

    /// After a helper call: the earlier accesses' status from `Ctx::spill` (`mem_call`).
    fn reload_status(&mut self) {
        if self.status {
            let ctx = self.ctx();
            let v = self
                .b
                .ins()
                .load(I64, mf(), ctx, offset_of!(Ctx, spill) as i32);
            self.b.def_var(self.pend, v);
        }
    }

    /// The exception exit for the current instruction: the instruction did not complete; the
    /// flags are those before it; `regs.pc` is its address.
    fn exc_exit_here(&mut self) {
        let d = self.info.insns[self.cur];
        // An earlier access of the instruction that returned `ST_MMR` cleared the flags it
        // set: restore them, as an exit straight after it would.
        if let Some(st) = self.status() {
            let v = self.stop_with_mmr(st, None);
            self.st_ctx(v, offset_of!(Ctx, stop));
        }
        self.flush_flags();
        self.store_cyc_at(self.cur);
        self.account(self.cur);
        self.store_pc_const(d.pc);
        self.ret(EXIT_EXC);
    }

    /// An exception the translated code detects itself (a misaligned branch target).
    fn jit_exception(&mut self, code: u32) {
        let old = self.tag(tag::EXC);
        let d = self.info.insns[self.cur];
        let c = self.c32(code);
        self.st_ctx(c, offset_of!(Ctx, exc_code));
        let p = self.c32(d.pc);
        self.st_ctx(p, offset_of!(Ctx, exc_pc));
        self.exc_exit_here();
        self.untag(old);
    }

    /// `dag::modify` of index register `n` (circular buffering), inline: in 64 bits,
    /// `i + m`, less L when a non-negative modify reaches `B + L`, plus L when a negative one
    /// falls below B. With L = 0 neither changes the sum, so the `L = 0` case needs no test.
    fn dag(&mut self, i: Value, m: Dm, n: usize) -> Value {
        let l = self.load_loc(Loc::Off((offset_of!(Regs, l) + 4 * n) as u32));
        let bb = self.load_loc(Loc::Off((offset_of!(Regs, b) + 4 * n) as u32));
        let i = self.b.ins().uextend(I64, i);
        let l = self.b.ins().uextend(I64, l);
        let bb = self.b.ins().uextend(I64, bb);
        let up = |e: &mut Self, nv: Value| {
            let end = e.b.ins().iadd(bb, l);
            let c = e.b.ins().icmp(IntCC::SignedGreaterThanOrEqual, nv, end);
            let w = e.b.ins().isub(nv, l);
            e.b.ins().select(c, w, nv)
        };
        let down = |e: &mut Self, nv: Value| {
            let c = e.b.ins().icmp(IntCC::SignedLessThan, nv, bb);
            let w = e.b.ins().iadd(nv, l);
            e.b.ins().select(c, w, nv)
        };
        let r = match m {
            Dm::Imm(d) => {
                let nv = self.b.ins().iadd_imm_s(i, i64::from(d));
                if d >= 0 {
                    up(self, nv)
                } else {
                    down(self, nv)
                }
            }
            Dm::Reg(m) => {
                let m = self.b.ins().sextend(I64, m);
                let nv = self.b.ins().iadd(i, m);
                let u = up(self, nv);
                let dn = down(self, nv);
                let neg = self.b.ins().icmp_imm_s(IntCC::SignedLessThan, m, 0);
                self.b.ins().select(neg, dn, u)
            }
        };
        self.b.ins().ireduce(I32, r)
    }

    // ---- instructions ---------------------------------------------------------------------

    fn insn(&mut self, i: usize) {
        let d = self.info.insns[i];
        let last = i + 1 == self.info.insns.len();
        let plan = self.info.plans[i];
        if d.slow {
            self.slow(i, last);
            return;
        }
        match plan {
            p if d.par.is_some() => self.bundle(i, p),
            Plan::BrCc { target, when } => {
                let cc = self.flag(F_CC);
                self.branch_on(cc, target, when);
                return;
            }
            Plan::Lsetup {
                unit,
                skip: Some(k),
                ..
            } => {
                // The loop's registers are written whether it is skipped or not.
                self.simple(plan);
                let lc = self.ld(I32, (offset_of!(Regs, lc) + 4 * unit) as i32);
                let cc = if k.le {
                    IntCC::SignedLessThanOrEqual
                } else {
                    IntCC::Equal
                };
                let skip = self.b.ins().icmp_imm_s(cc, lc, 0);
                self.branch_on(skip, k.to, true);
                return;
            }
            Plan::Jump { target } => {
                let t = self.resolve_target(target);
                self.end_block(t, false);
                return;
            }
            Plan::Call { target } => {
                let t = self.resolve_target(target);
                let ret = self.loop_fallthrough_value(d.pc, d.next);
                self.st(ret, offset_of!(Regs, rets) as i32);
                // The interpreter reports the entry after writing RETS (`exec_slot`, CALL); the
                // hook sees only the target, so `end_block` calls it at the block's end, where
                // the least state is live.
                self.entry = self.info.func_entry;
                self.end_block(t, false);
                return;
            }
            Plan::Rts => {
                let t = self.load_loc(Loc::Off(offset_of!(Regs, rets) as u32));
                self.end_block(Next::Dynamic(t), false);
                return;
            }
            // `exec_slot`'s RTI: IPEND and the model line (`h_sys`), then the branch to RETI
            // as the slow path takes it, an event exit that is a stop point.
            Plan::Rti => {
                self.call_sys(i, helpers::SYS_RTI, 0);
                let t = self.load_loc(Loc::Off(offset_of!(Regs, reti) as u32));
                self.end_block(Next::Dynamic(t), false);
                return;
            }
            // The slow path's IDLE exit: the flags and cycles stored, the instruction counted,
            // the pc after it, `EXIT_IDLE` (no stop point). The flat mode completes it.
            Plan::Idle if !self.env.flat => {
                self.flush_flags();
                self.store_cyc_at(i);
                self.account(i + 1);
                self.store_pc_const(d.next);
                self.ret(EXIT_IDLE);
                return;
            }
            Plan::Raise { n } => self.call_sys(i, helpers::SYS_RAISE, u32::from(n)),
            p => self.simple(p),
        }
        if last {
            self.end_block(Next::Static(d.next), true);
        } else if let Some(st) = self.status() {
            // The access polled the lines or hit code: the dispatcher's visit, inline.
            self.status_check(i, st, Next::Static(d.next), None);
        }
    }

    /// A native multi-issue bundle (`plan::plan_bundle`): the slots in the interpreter's order,
    /// each reading the registers as they were before the bundle (PRM p. 8-351; `exec_insn`
    /// reads every operand from its snapshot `rd`). The snapshot holds the old value of every
    /// register a slot writes, loaded on the slots' main line just before the first write, so
    /// it dominates every later use.
    fn bundle(&mut self, i: usize, p0: Plan) {
        let d = self.info.insns[i];
        let mut snap = Vec::new();
        for s in d.insn.slots() {
            for r in s.writes.iter() {
                if let Some(Loc::Off(o)) = super::plan::loc(r) {
                    if !snap.iter().any(|e: &(u32, Option<Value>)| e.0 == o) {
                        snap.push((o, None));
                    }
                }
            }
        }
        self.snap = Some(snap);
        self.simple(p0);
        for p in d.par.unwrap_or([Plan::Nop; 2]) {
            self.simple(p);
        }
        self.snap = None;
    }

    /// Leave for the dispatcher after instruction `i` completed, continuing at `next`, first
    /// storing `stop` (an `I64`) to `ctx.stop`: 1 when instruction `i` was a stop point of the
    /// turn-end rule, with [`STOP_MMR`] added after an `ST_MMR` access.
    fn event_exit_stop(&mut self, i: usize, next: Next, stop: Option<Value>) {
        if let Some(v) = stop {
            self.st_ctx(v, offset_of!(Ctx, stop));
        }
        self.flush_flags();
        self.store_cyc_exit(i);
        self.account(i + 1);
        match next {
            Next::Static(pc) => self.store_pc_const(pc),
            Next::Dynamic(v) => self.store_pc(v),
        }
        self.ret(EXIT_EVENT);
    }

    /// Whether an event is pending, as `Cec::pending` decides it at the dispatcher (an `I8`):
    /// the lowest set bit of `ILAT & (IMASK | ALWAYS_ENABLED) & 0xffff` is below the lowest
    /// active level of `IPEND & !DISABLE`, and is not an interrupt held by IPEND[4] (HRM
    /// "Servicing Interrupts"; `interp/cec.rs`). `ctz` of 0 is 32 here, which no level reaches,
    /// so an empty `enabled` is never pending and an empty `active` is level 16's "none".
    fn pending_event(&mut self) -> Value {
        let ilat = self.ld(I32, offset_of!(Regs, ilat) as i32);
        let imask = self.ld(I32, offset_of!(Regs, imask) as i32);
        let ipend = self.ld(I32, offset_of!(Regs, ipend) as i32);
        let m = self.b.ins().bor_imm_s(imask, i64::from(ALWAYS_ENABLED));
        let en = self.b.ins().band(ilat, m);
        let en = self.b.ins().band_imm_s(en, 0xffff);
        let level = self.b.ins().ctz(en);
        let act = self.b.ins().band_imm_s(ipend, i64::from(!DISABLE & 0xffff));
        let alevel = self.b.ins().ctz(act);
        let above = self.b.ins().icmp(IntCC::UnsignedLessThan, level, alevel);
        let hw = self.b.ins().icmp_imm_s(
            IntCC::UnsignedGreaterThanOrEqual,
            level,
            i64::from(LEVEL_IVHW),
        );
        let dis = self.b.ins().band_imm_s(ipend, i64::from(DISABLE));
        let dis = self.b.ins().icmp_imm_s(IntCC::NotEqual, dis, 0);
        let held = self.b.ins().band(hw, dis);
        self.b.ins().band_not(above, held)
    }

    /// `ctx.stop` for an exit after an instruction with status `st`: `stop` (0 or 1, none is
    /// 0), with [`STOP_MMR`] added when an access returned `ST_MMR`.
    fn stop_with_mmr(&mut self, st: Value, stop: Option<Value>) -> Value {
        const _: () = assert!(ST_MMR >> 2 == STOP_MMR);
        let m = self.b.ins().band_imm_s(st, ST_MMR);
        let m = self.b.ins().ushr_imm_s(m, 2);
        match stop {
            Some(v) => self.b.ins().bor(m, v),
            None => m,
        }
    }

    /// The dispatcher's visit between instruction `i` (helper status `st`, nonzero bits
    /// `ST_EXIT` and `ST_MMR`) and `next`. `ST_EXIT` leaves as before; `ST_MMR` alone
    /// continues in a fresh block: the helper returns it only when the visit would have
    /// re-entered translated code at `next` (`Translator::mmr_status`, which also tests the
    /// soft budget and `Cec::pending`, so the generated code stays small).
    fn status_check(&mut self, i: usize, st: Value, next: Next, stop: Option<Value>) {
        let old = self.tag(tag::STATUS);
        let leave = self.b.create_block();
        let cont = self.b.create_block();
        let ex = self.b.ins().band_imm_s(st, ST_EXIT);
        self.b.ins().brif(ex, leave, &[], cont, &[]);
        self.b.seal_block(leave);
        self.b.seal_block(cont);
        self.b.set_cold_block(leave);
        self.b.switch_to_block(leave);
        let stopv = self.stop_with_mmr(st, stop);
        self.event_exit_stop(i, next, Some(stopv));
        self.b.switch_to_block(cont);
        self.untag(old);
    }

    /// An event-sensitive instruction alone whose only effect the dispatcher's visit acts on
    /// is on `Cec::pending`'s inputs, which the inline pending test reads: CLI or STI (IMASK);
    /// also `[--SP] = RETI` and `RETI = [SP++]` (IPEND[4],
    /// which `Interp::supervisor` and the stack alias ignore) and `RAISE n` (ILAT, through
    /// `h_sys`). None changes the mode, CCEN, a CPLB, a loop bottom or a trap.
    fn pending_only(&self, i: usize) -> bool {
        self.info.insns[i].par.is_none()
            && matches!(
                self.info.plans[i],
                Plan::Cli { .. }
                    | Plan::Sti { .. }
                    | Plan::PushSys { r: SysReg::Reti }
                    | Plan::PopSys { r: SysReg::Reti }
                    | Plan::Raise { .. }
            )
    }

    fn resolve_target(&mut self, t: Tgt) -> Next {
        let d = self.info.insns[self.cur];
        match t {
            Tgt::Static(a) => {
                if a & 1 != 0 {
                    self.jit_exception(0x2a);
                    // Unreachable continuation; give the caller something well-formed.
                    let dead = self.b.create_block();
                    self.b.seal_block(dead);
                    self.b.switch_to_block(dead);
                }
                Next::Static(a)
            }
            Tgt::Reg(l) | Tgt::PcPlusReg(l) => {
                let mut v = self.load_loc(l);
                if matches!(t, Tgt::PcPlusReg(_)) {
                    v = self.b.ins().iadd_imm_s(v, i64::from(d.pc));
                }
                let odd = self.b.ins().band_imm_s(v, 1);
                let exc = self.b.create_block();
                let ok = self.b.create_block();
                self.b.ins().brif(odd, exc, &[], ok, &[]);
                self.b.seal_block(exc);
                self.b.seal_block(ok);
                self.b.set_cold_block(exc);
                self.b.switch_to_block(exc);
                self.jit_exception(0x2a);
                self.b.switch_to_block(ok);
                Next::Dynamic(v)
            }
        }
    }

    /// The end of a block that branches to `target` when `cc` is `when` and falls through
    /// otherwise.
    fn branch_on(&mut self, cc: Value, target: u32, when: bool) {
        let d = self.info.insns[self.cur];
        // Both arms end the block with the same ASTAT and CYCLES (the branch writes neither, and
        // neither arm leaves before storing them): store them once, before the split.
        let old = self.tag(tag::CHAIN);
        self.flush_flags_clean();
        if self.info.charge.is_none() {
            self.store_cyc_at(self.cur);
            self.cyc_stored = true;
        }
        self.end_stored = true;
        self.untag(old);
        let taken = self.b.create_block();
        let fall = self.b.create_block();
        if when {
            self.b.ins().brif(cc, taken, &[], fall, &[]);
        } else {
            self.b.ins().brif(cc, fall, &[], taken, &[]);
        }
        self.b.seal_block(taken);
        self.b.seal_block(fall);
        self.b.switch_to_block(taken);
        // A taken branch performs no loop action; the shared end-of-block code must not add
        // one, so the bottom logic is applied on the fall-through path only.
        self.end_block_inner(Next::Static(target), false, true);
        self.b.switch_to_block(fall);
        self.end_block(Next::Static(d.next), true);
    }

    /// The end of the block: the loop logic (when the block ends at a known bottom and the
    /// instruction fell through), the pending event exit, then chaining.
    fn end_block(&mut self, next: Next, fell_through: bool) {
        self.end_block_inner(next, fell_through, true);
    }

    fn end_block_inner(&mut self, next: Next, fell_through: bool, use_cell_target: bool) {
        self.arm = Some(!fell_through);
        let d = self.info.insns[self.cur];
        let last = self.cur + 1 == self.info.insns.len();
        debug_assert!(last);
        // Whether the last instruction is a stop point of the turn-end rule (`Budget::overrun`):
        // a terminator, or a taken loop-back (the address left the fall-through).
        let mut stop = None;
        let outer = self.tag(tag::LOOP);
        let next = if fell_through && self.info.bottom {
            let v = match next {
                Next::Static(a) => self.c32(a),
                Next::Dynamic(v) => v,
            };
            let v = self.loop_fallthrough_dynamic(d.pc, v);
            if !d.term {
                let fall = self.c32(d.next);
                let back = self.b.ins().icmp(IntCC::NotEqual, v, fall);
                stop = Some(self.b.ins().uextend(I64, back));
            }
            Next::Dynamic(v)
        } else {
            next
        };
        if d.term {
            stop = Some(self.c64(1));
        }
        self.tag(tag::EVENT);
        let st = self.status();
        self.status = false;
        if d.event && self.pending_only(self.cur) {
            // What the dispatcher's visit would do differently from a
            // chained entry is take a pending event (its inputs changed; nothing else did), or,
            // after a push or pop whose access asked to leave (`ST_EXIT`), what it does after
            // any such access (as `status_check`; `ST_MMR` alone continues as there).
            let pend = (!self.env.flat && !self.env.ev_neg).then(|| {
                if self.env.self_nest {
                    self.b.ins().iconst(types::I8, 1)
                } else {
                    self.pending_event()
                }
            });
            let ex = st.map(|st| {
                let ex = self.b.ins().band_imm_s(st, ST_EXIT);
                self.b.ins().icmp_imm_s(IntCC::NotEqual, ex, 0)
            });
            let leave_v = match (pend, ex) {
                (Some(p), Some(x)) => Some(self.b.ins().bor(p, x)),
                (p, x) => p.or(x),
            };
            if let Some(v) = leave_v {
                let leave = self.b.create_block();
                let cont = self.b.create_block();
                self.b.ins().brif(v, leave, &[], cont, &[]);
                self.b.seal_block(leave);
                self.b.seal_block(cont);
                self.b.set_cold_block(leave);
                self.b.switch_to_block(leave);
                let stopv = match st {
                    Some(st) => Some(self.stop_with_mmr(st, stop)),
                    None => stop,
                };
                self.event_exit_stop(self.cur, next_copy(&next), stopv);
                self.b.switch_to_block(cont);
            }
        } else if d.event {
            let stop = match st {
                Some(st) => Some(self.stop_with_mmr(st, stop)),
                None => stop,
            };
            self.event_exit_stop(self.cur, next, stop);
            self.untag(outer);
            return;
        } else if let Some(st) = st {
            self.status_check(self.cur, st, next_copy(&next), stop);
        }
        self.tag(tag::CHAIN);
        if !self.end_stored {
            self.flush_flags();
        }
        if !self.cyc_stored {
            self.store_cyc_exit(self.cur);
        }
        let (next, nb) = if std::mem::take(&mut self.entry) {
            self.tag(tag::HOOK);
            let r = self.func_entry(next);
            self.tag(tag::CHAIN);
            r
        } else {
            (next, self.budget_after(self.info.insns.len()))
        };
        let nb = self.less_exit(nb);
        if let Some(stop) = stop {
            let when = if d.term { None } else { Some(stop) };
            self.tag(tag::STOP);
            self.stop_check(nb, when, next_copy(&next));
            self.tag(tag::CHAIN);
        }
        match next {
            Next::Static(pc) => {
                let cell = if fell_through || !use_cell_target {
                    self.info.cell_next
                } else {
                    self.info.cell_target
                };
                self.chain_static(pc, cell, nb);
            }
            Next::Dynamic(v) => self.chain_dynamic(v, nb),
        }
        self.untag(outer);
    }

    /// The `func_entry` report of the block's final `CALL` to `next` (`h_entry`), made after
    /// the flags and CYCLES are stored, where only the chain state is live: it is stored before
    /// the call (a dynamic target to `regs.pc`) and loaded after it. Returns the target and the
    /// budget after the block.
    fn func_entry(&mut self, next: Next) -> (Next, Value) {
        let len = self.info.insns.len();
        self.spill_budget(len);
        let a = match next {
            Next::Static(a) => self.c32(a),
            Next::Dynamic(v) => {
                self.store_pc(v);
                v
            }
        };
        self.snap_all();
        let f = self.c64(self.env.h_entry as i64);
        let z = self.c32(0);
        let ctx = self.ctx();
        self.b
            .ins()
            .call_indirect(self.env.sig_entry, f, &[ctx, a, z]);
        let (_, _, nb) = self.reload_chain(len);
        let next = match next {
            Next::Static(a) => Next::Static(a),
            Next::Dynamic(_) => Next::Dynamic(self.ld(I32, offset_of!(Regs, pc) as i32)),
        };
        (next, nb)
    }

    /// The turn-end rule at a stop point (`when` an `I64` 0 or 1, `None` for a terminator,
    /// always a stop point): when the soft budget is used up (`nb <= ctx.over`, `nb` the budget
    /// after the block), leave with `EXIT_STOP` at `next` instead of chaining. The flags and
    /// cycles are already stored.
    fn stop_check(&mut self, nb: Value, when: Option<Value>, next: Next) {
        let c = self.ctx();
        let over = self
            .b
            .ins()
            .load(I64, mf(), c, offset_of!(Ctx, over) as i32);
        let soft_done = self.b.ins().icmp(IntCC::SignedLessThanOrEqual, nb, over);
        let leave_v = match when {
            None => soft_done,
            Some(stop) => {
                let soft_done = self.b.ins().uextend(I64, soft_done);
                self.b.ins().band(soft_done, stop)
            }
        };
        let leave = self.b.create_block();
        let cont = self.b.create_block();
        self.b.ins().brif(leave_v, leave, &[], cont, &[]);
        self.b.seal_block(leave);
        self.b.seal_block(cont);
        self.b.set_cold_block(leave);
        self.b.switch_to_block(leave);
        match next {
            Next::Static(pc) => self.store_pc_const(pc),
            Next::Dynamic(v) => self.store_pc(v),
        }
        self.st_ctx(nb, offset_of!(Ctx, budget));
        self.ret(EXIT_STOP);
        self.b.switch_to_block(cont);
    }

    /// The arguments for a chained successor: the state after this block's instructions (`nb`
    /// the budget).
    fn chain_args(&mut self, nb: Value) -> [Value; 6] {
        let st = self.st;
        [
            self.b.use_var(st.ctx),
            self.b.use_var(st.regs),
            nb,
            self.b.use_var(st.ccen),
            self.b.use_var(st.map),
            self.b.use_var(st.arena),
        ]
    }

    /// Leave for the dispatcher at `pc` after the whole block (`nb` the budget), with
    /// `EXIT_OK`.
    fn exit_ok(&mut self, pc: Value, nb: Value) {
        self.store_pc(pc);
        self.st_ctx(nb, offset_of!(Ctx, budget));
        self.ret(EXIT_OK);
    }

    fn chain_static(&mut self, pc: u32, cell: usize, nb: Value) {
        if !self.info.chain || cell == 0 {
            let p = self.c32(pc);
            self.exit_ok(p, nb);
            return;
        }
        let c = self.c64(cell as i64);
        let f = self.b.ins().load(I64, mf(), c, 0);
        let hit = self.b.create_block();
        let miss = self.b.create_block();
        self.b.ins().brif(f, hit, &[], miss, &[]);
        self.b.seal_block(hit);
        self.b.seal_block(miss);
        self.b.set_cold_block(miss);
        self.b.switch_to_block(hit);
        let args = self.chain_args(nb);
        self.b
            .ins()
            .return_call_indirect(self.env.sig_block, f, &args);
        self.b.switch_to_block(miss);
        self.st_ctx(c, offset_of!(Ctx, miss_cell));
        let p = self.c32(pc);
        self.exit_ok(p, nb);
    }

    fn chain_dynamic(&mut self, t: Value, nb: Value) {
        if !self.info.table {
            self.exit_ok(t, nb);
            return;
        }
        let idx = self.b.ins().ushr_imm_s(t, 1);
        let idx = self.b.ins().band_imm_s(idx, i64::from(TABLE_MASK));
        let idx = self.b.ins().uextend(I64, idx);
        let off = self.b.ins().ishl_imm_s(idx, 4);
        let base = self.c64(self.env.table as i64);
        let e = self.b.ins().iadd(base, off);
        let epc = self.b.ins().load(I32, mf(), e, 0);
        let f = self.b.ins().load(I64, mf(), e, 8);
        let same = self.b.ins().icmp(IntCC::Equal, epc, t);
        let has = self.b.ins().icmp_imm_s(IntCC::NotEqual, f, 0);
        let ok = self.b.ins().band(same, has);
        let hit = self.b.create_block();
        let miss = self.b.create_block();
        self.b.ins().brif(ok, hit, &[], miss, &[]);
        self.b.seal_block(hit);
        self.b.seal_block(miss);
        self.b.set_cold_block(miss);
        self.b.switch_to_block(hit);
        let args = self.chain_args(nb);
        self.b
            .ins()
            .return_call_indirect(self.env.sig_block, f, &args);
        self.b.switch_to_block(miss);
        self.exit_ok(t, nb);
    }

    /// The hardware-loop logic for an instruction at `pc` falling through to `next` (PRM
    /// pp. 4-28, 4-29): unit 1 first, a loop-back at LC >= 2, a decrement to 0 at LC == 1;
    /// unit 0 only when unit 1 did not loop back. Returns the address to continue at.
    fn loop_fallthrough_dynamic(&mut self, pc: u32, next: Value) -> Value {
        let out = self.b.declare_var(I32);
        self.b.def_var(out, next);
        let done = self.b.create_block();
        let check0 = self.b.create_block();
        let pcv = self.c32(pc);
        for (unit, after) in [(1usize, check0), (0usize, done)] {
            let lb = self.ld(I32, (offset_of!(Regs, lb) + 4 * unit) as i32);
            let is_bottom = self.b.ins().icmp(IntCC::Equal, lb, pcv);
            let at = self.b.create_block();
            self.b.ins().brif(is_bottom, at, &[], after, &[]);
            self.b.seal_block(at);
            self.b.switch_to_block(at);
            let lc_off = (offset_of!(Regs, lc) + 4 * unit) as i32;
            let lc = self.ld(I32, lc_off);
            let many = self
                .b
                .ins()
                .icmp_imm_s(IntCC::UnsignedGreaterThanOrEqual, lc, 2);
            let back = self.b.create_block();
            let dec = self.b.create_block();
            self.b.ins().brif(many, back, &[], dec, &[]);
            self.b.seal_block(back);
            self.b.seal_block(dec);
            self.b.switch_to_block(back);
            let lc1 = self.b.ins().iadd_imm_s(lc, -1);
            self.st(lc1, lc_off);
            let lt = self.ld(I32, (offset_of!(Regs, lt) + 4 * unit) as i32);
            self.b.def_var(out, lt);
            self.b.ins().jump(done, &[]);
            self.b.switch_to_block(dec);
            let one = self.b.ins().icmp_imm_s(IntCC::Equal, lc, 1);
            let zero = self.c32(0);
            let nlc = self.b.ins().select(one, zero, lc);
            self.st(nlc, lc_off);
            self.b.ins().jump(after, &[]);
            self.b.seal_block(after);
            self.b.switch_to_block(after);
        }
        // `done` is current here (the loop ended by switching to it).
        self.b.use_var(out)
    }

    /// RETS for a `CALL`: the loop top when the call is a loop bottom (p. 8-128), else `next`.
    fn loop_fallthrough_value(&mut self, pc: u32, next: u32) -> Value {
        let n = self.c32(next);
        if self.info.bottom {
            self.loop_fallthrough_dynamic(pc, n)
        } else {
            n
        }
    }

    // ---- the slow path --------------------------------------------------------------------

    /// A taken branch the slow path made (CYCLES stored by it, the call's base): its exit cost
    /// added to CYCLES; `nb` less it.
    fn slow_taken_exit(&mut self, nb: Value) -> Value {
        let x = self.exit_value(self.info.insns.len() - 1);
        if let (Some(x), false) = (x, self.env.flat) {
            let c = self.load_cycles();
            let ccen = self.ccen();
            let d = self.b.ins().imul(ccen, x);
            let c = self.b.ins().iadd(c, d);
            self.store_cycles(c);
        }
        self.less_units(nb, x)
    }

    fn slow(&mut self, i: usize, last: bool) {
        let d = self.info.insns[i];
        self.tag(tag::SLOWOP);
        self.flush_flags();
        self.store_cyc_at(i);
        self.spill_budget(i);
        self.snap_all();
        let f = self.c64(self.env.h_slow as i64);
        let id = self.c64(self.info.id as i64);
        let idx = self.c32(i as u32);
        let ctx = self.ctx();
        let call = self
            .b
            .ins()
            .call_indirect(self.env.sig_slow, f, &[ctx, id, idx]);
        let st = self.b.inst_results(call)[0];
        // The instruction may have written ASTAT and CYCLES (taken as the new bases) and
        // changed the mode (`h_slow` re-selected `ctx.map`).
        self.after_call(i, true);
        self.reset_flags();
        self.cyc_base = i + 1;
        // `ST_EXIT` or `ST_MMR`: the instruction completed and touched an MMR (`h_slow`); the
        // status is checked after it as a load's or store's is.
        let exit_st = self.b.ins().band_imm_s(st, ST_EXIT | ST_MMR);
        let is_exit = self.b.ins().icmp(IntCC::Equal, exit_st, st);
        let zero = self.c64(0);
        let not_fell = self.b.ins().select(is_exit, zero, st);
        let fell = self.b.create_block();
        let other = self.b.create_block();
        self.b.ins().brif(not_fell, other, &[], fell, &[]);
        self.b.seal_block(fell);
        self.b.seal_block(other);

        // Not a plain fall-through: an exception, a branch, IDLE or a halt.
        self.b.switch_to_block(other);
        let is_exc = self.b.ins().icmp_imm_s(IntCC::Equal, st, ST_EXC);
        let exc = self.b.create_block();
        let rest = self.b.create_block();
        self.b.ins().brif(is_exc, exc, &[], rest, &[]);
        self.b.seal_block(exc);
        self.b.seal_block(rest);
        self.b.set_cold_block(exc);
        self.b.switch_to_block(exc);
        // The interpreter has set what the exception needs (RETX-relative PC for EXCPT).
        self.account(i);
        self.ret(EXIT_EXC);
        self.b.switch_to_block(rest);
        let is_branch = self.b.ins().icmp_imm_s(IntCC::Equal, st, ST_BRANCH);
        let br = self.b.create_block();
        let stop = self.b.create_block();
        self.b.ins().brif(is_branch, br, &[], stop, &[]);
        self.b.seal_block(br);
        self.b.seal_block(stop);
        self.b.set_cold_block(stop);
        self.b.switch_to_block(br);
        // A branch is only possible from a terminator (flow != Seq), so this ends the block and
        // is a stop point of the turn-end rule.
        if d.event {
            let one = self.c64(1);
            self.st_ctx(one, offset_of!(Ctx, stop));
            self.arm = Some(true);
            let nb = self.budget_after(i + 1);
            let nb = self.slow_taken_exit(nb);
            self.st_ctx(nb, offset_of!(Ctx, budget));
            self.ret(EXIT_EVENT);
        } else {
            let t = self.load_loc(Loc::Off(offset_of!(Regs, pc) as u32));
            let nb = self.budget_after(self.info.insns.len());
            self.arm = Some(true);
            let nb = self.slow_taken_exit(nb);
            self.stop_check(nb, None, Next::Dynamic(t));
            self.chain_dynamic(t, nb);
        }
        self.arm = None;
        self.b.switch_to_block(stop);
        self.account(i + 1);
        self.store_pc_const(d.next);
        let is_idle = self.b.ins().icmp_imm_s(IntCC::Equal, st, ST_IDLE);
        let idle = self.c64(EXIT_IDLE);
        let halt = self.c64(EXIT_HALT);
        let code = self.b.ins().select(is_idle, idle, halt);
        self.b.ins().return_(&[code]);

        self.b.switch_to_block(fell);
        self.note_status(exit_st);
        self.tag(tag::OP);
        if last {
            self.end_block(Next::Static(d.next), true);
        } else if let Some(st) = self.status() {
            self.status_check(i, st, Next::Static(d.next), None);
        }
    }

    // ---- straight-line operations ---------------------------------------------------------

    fn simple(&mut self, p: Plan) {
        match p {
            Plan::Nop | Plan::Slow => {}
            Plan::Mov { dst, src } => {
                let v = self.rd(src);
                self.wr(dst, v);
            }
            Plan::MovCond { dst, src, when } => {
                let cc = self.flag(F_CC);
                let cur = self.rd(dst);
                let v = self.rd(src);
                let r = if when {
                    self.b.ins().select(cc, v, cur)
                } else {
                    self.b.ins().select(cc, cur, v)
                };
                self.wr(dst, r);
            }
            Plan::Alu32 { dst, a, b, op, sat } => self.alu32(dst, a, b, op, sat),
            Plan::Not32 { dst, a } => {
                let x = self.rd(a);
                let r = self.b.ins().bnot(x);
                self.wr(dst, r);
                self.set_zn32(r);
                self.set_flag_const(F_AC0, false);
                let z = self.c32(0);
                self.set_v(z);
            }
            Plan::Neg32 { dst, a, sat } => {
                let x = self.rd(a);
                let neg = self.b.ins().ineg(x);
                let min = self.c32(0x8000_0000);
                let ov = self.b.ins().icmp(IntCC::Equal, x, min);
                let r = if sat {
                    let m = self.c32(0x7fff_ffff);
                    self.b.ins().select(ov, m, neg)
                } else {
                    neg
                };
                self.wr(dst, r);
                self.set_zn32(r);
                self.set_v_bool(ov);
            }
            Plan::MinMax32 { dst, a, b, max } => {
                let x = self.rd(a);
                let y = self.rd(b);
                let r = if max {
                    self.b.ins().smax(x, y)
                } else {
                    self.b.ins().smin(x, y)
                };
                self.wr(dst, r);
                self.set_zn32(r);
                let z = self.c32(0);
                self.set_v(z);
            }
            Plan::MinMax16V { dst, a, b, max } => {
                let x = self.rd(a);
                let y = self.rd(b);
                let pick = |e: &mut Self, p: Value, q: Value| {
                    if max {
                        e.b.ins().smax(p, q)
                    } else {
                        e.b.ins().smin(p, q)
                    }
                };
                let xh = self.b.ins().sshr_imm_s(x, 16);
                let yh = self.b.ins().sshr_imm_s(y, 16);
                let h = pick(self, xh, yh);
                let xl = self.b.ins().ishl_imm_s(x, 16);
                let xl = self.b.ins().sshr_imm_s(xl, 16);
                let yl = self.b.ins().ishl_imm_s(y, 16);
                let yl = self.b.ins().sshr_imm_s(yl, 16);
                let l = pick(self, xl, yl);
                let h = self.b.ins().ishl_imm_s(h, 16);
                let l = self.b.ins().band_imm_s(l, 0xffff);
                let r = self.b.ins().bor(h, l);
                self.wr(dst, r);
                // AZ: either half zero; AN: either half negative (`flag_zn16_any`).
                let lz = self.b.ins().icmp_imm_s(IntCC::Equal, l, 0);
                let hz = self.b.ins().icmp_imm_s(IntCC::Equal, h, 0);
                let z = self.b.ins().bor(lz, hz);
                self.set_flag_bool(F_AZ, z);
                let signs = self.c32(0x8000_8000);
                let n = self.b.ins().band(r, signs);
                let n = self.b.ins().icmp_imm_s(IntCC::NotEqual, n, 0);
                self.set_flag_bool(F_AN, n);
                let z = self.c32(0);
                self.set_v(z);
            }
            Plan::AddAc0 {
                dst,
                a,
                b,
                sub,
                sat,
            } => {
                // a + b + AC0, or a + ~b + AC0 (`add32c`, `sub32c`).
                let x = self.rd(a);
                let y = self.rd(b);
                let y = if sub { self.b.ins().bnot(y) } else { y };
                let c = self.flag(F_AC0);
                let s1 = self.b.ins().iadd(x, y);
                let r = self.b.ins().iadd(s1, c);
                let c1 = self.b.ins().icmp(IntCC::UnsignedLessThan, s1, x);
                let c2 = self.b.ins().icmp(IntCC::UnsignedLessThan, r, s1);
                let carry = self.b.ins().bor(c1, c2);
                let p = self.b.ins().bxor(x, r);
                let q = self.b.ins().bxor(y, r);
                let m = self.b.ins().band(p, q);
                let ov = self.b.ins().ushr_imm_s(m, 31);
                let r = if sat {
                    let sign = self.b.ins().sshr_imm_s(x, 31);
                    let lim = self.b.ins().bxor_imm_s(sign, 0x7fff_ffff);
                    self.b.ins().select(ov, lim, r)
                } else {
                    r
                };
                self.wr(dst, r);
                self.set_zn32(r);
                self.set_flag_bool(F_AC0, carry);
                self.set_v(ov);
            }
            Plan::Abs32 { dst, a } => {
                let x = self.rd(a);
                let neg = self.b.ins().ineg(x);
                let lt = self.b.ins().icmp_imm_s(IntCC::SignedLessThan, x, 0);
                let ab = self.b.ins().select(lt, neg, x);
                let min = self.c32(0x8000_0000);
                let ov = self.b.ins().icmp(IntCC::Equal, x, min);
                let lim = self.c32(0x7fff_ffff);
                let r = self.b.ins().select(ov, lim, ab);
                self.wr(dst, r);
                let z = self.b.ins().icmp_imm_s(IntCC::Equal, r, 0);
                self.set_flag_bool(F_AZ, z);
                self.set_flag_const(F_AN, false);
                self.set_v_bool(ov);
            }
            Plan::AccSet { acc, src, signed } => {
                let x = self.rd(src);
                let v = if signed {
                    let v = self.b.ins().sextend(I64, x);
                    self.b.ins().band_imm_u(v, ACC_BITS)
                } else {
                    self.b.ins().uextend(I64, x)
                };
                self.st(v, Self::acc_off(acc));
            }
            Plan::AShift16VImm { dst, a, n, sat } => {
                // `shift::ashift16` for a constant `n`, on each half.
                let x = self.rd(a);
                let one = |e: &mut Self, v: Value| {
                    if n <= 0 {
                        let r = e.b.ins().sshr_imm_s(v, i64::from(-n));
                        return (r, None);
                    }
                    // 16 bits shifted by at most 15: nothing is lost in 32.
                    let w = e.b.ins().ishl_imm_s(v, i64::from(n));
                    let r = e.b.ins().ireduce(types::I16, w);
                    let r = e.b.ins().sextend(I32, r);
                    let ov = e.b.ins().icmp(IntCC::NotEqual, r, w);
                    if !sat {
                        return (r, Some(ov));
                    }
                    let s = e.b.ins().sshr_imm_s(v, 31);
                    let lim = e.b.ins().bxor_imm_s(s, 0x7fff);
                    (e.b.ins().select(ov, lim, r), Some(ov))
                };
                let (h, l) = self.halves_signed(x);
                let (h, oh) = one(self, h);
                let (l, ol) = one(self, l);
                self.wr_halves(dst, h, l);
                let z = self.either_zero(h, l);
                self.set_flag_bool(F_AZ, z);
                let neg = self.b.ins().bor(h, l);
                let neg = self.b.ins().icmp_imm_s(IntCC::SignedLessThan, neg, 0);
                self.set_flag_bool(F_AN, neg);
                match (oh, ol) {
                    (Some(a), Some(b)) => {
                        let ov = self.b.ins().bor(a, b);
                        self.set_v_bool(ov);
                    }
                    _ => {
                        let zero = self.c32(0);
                        self.set_v(zero);
                    }
                }
            }
            Plan::Abs16V { dst, a } => {
                let x = self.rd(a);
                let zero = self.c32(0);
                let (h, l) = self.halves_signed(x);
                let one = |e: &mut Self, v: Value| {
                    let v = e.b.ins().iabs(v);
                    e.sat16_top(v)
                };
                let (h, oh) = one(self, h);
                let (l, ol) = one(self, l);
                self.wr_halves(dst, h, l);
                let z = self.either_zero(h, l);
                self.set_flag_bool(F_AZ, z);
                self.set_flag(F_AN, zero);
                let ov = self.b.ins().bor(oh, ol);
                self.set_v_bool(ov);
            }
            Plan::Neg16V { dst, a } => {
                let x = self.rd(a);
                let (h, l) = self.halves_signed(x);
                let carry = self.b.ins().icmp_imm_s(IntCC::Equal, l, 0);
                let one = |e: &mut Self, v: Value| {
                    let v = e.b.ins().ineg(v);
                    e.sat16_top(v)
                };
                let (h, oh) = one(self, h);
                let (l, ol) = one(self, l);
                self.wr_halves(dst, h, l);
                let z = self.either_zero(h, l);
                self.set_flag_bool(F_AZ, z);
                let n = self.b.ins().bor(h, l);
                let n = self.b.ins().icmp_imm_s(IntCC::SignedLessThan, n, 0);
                self.set_flag_bool(F_AN, n);
                self.set_flag_bool(F_AC0, carry);
                let ov = self.b.ins().bor(oh, ol);
                self.set_v_bool(ov);
            }
            Plan::AddSub32Dual {
                sum,
                diff,
                a,
                b,
                sat,
            } => {
                let x = self.rd(a);
                let y = self.rd(b);
                let p = self.b.ins().iadd(x, y);
                let m = self.b.ins().isub(x, y);
                let carry = self.b.ins().icmp(IntCC::UnsignedLessThan, p, x);
                // Overflow: the sum unlike both operands; the difference unlike `x` where the
                // operands differ.
                let px = self.b.ins().bxor(p, x);
                let py = self.b.ins().bxor(p, y);
                let op = self.b.ins().band(px, py);
                let op = self.b.ins().icmp_imm_s(IntCC::SignedLessThan, op, 0);
                let mx = self.b.ins().bxor(m, x);
                let xy = self.b.ins().bxor(x, y);
                let om = self.b.ins().band(mx, xy);
                let om = self.b.ins().icmp_imm_s(IntCC::SignedLessThan, om, 0);
                let (p, m) = if sat {
                    // The sign of the exact result is that of `x`.
                    let s = self.b.ins().sshr_imm_s(x, 31);
                    let lim = self.b.ins().bxor_imm_s(s, 0x7fff_ffff);
                    (
                        self.b.ins().select(op, lim, p),
                        self.b.ins().select(om, lim, m),
                    )
                } else {
                    (p, m)
                };
                self.wr(sum, p);
                self.wr(diff, m);
                let z = self.either_zero(p, m);
                self.set_flag_bool(F_AZ, z);
                let n = self.b.ins().bor(p, m);
                let n = self.b.ins().icmp_imm_s(IntCC::SignedLessThan, n, 0);
                self.set_flag_bool(F_AN, n);
                self.set_flag_bool(F_AC0, carry);
                let ov = self.b.ins().bor(op, om);
                self.set_v_bool(ov);
            }
            Plan::AccZero { n } => {
                let z = self.b.ins().iconst(I64, 0);
                if n == 2 {
                    self.st(z, Self::acc_off(0));
                    self.st(z, Self::acc_off(1));
                } else {
                    self.st(z, Self::acc_off(n));
                }
            }
            Plan::RdCycles { dst, hi } => {
                let c = self.cyc_at(self.cur);
                let c = if hi {
                    self.b.ins().ushr_imm_s(c, 32)
                } else {
                    c
                };
                let c = self.b.ins().ireduce(I32, c);
                self.wr(dst, c);
            }
            Plan::Add16 {
                dst,
                a,
                b,
                sub,
                sat,
            } => self.add16(dst, a, b, sub, sat),
            Plan::Ext {
                dst,
                src,
                bits,
                signed,
            } => {
                let x = self.rd(src);
                let r = if signed {
                    let s = self.b.ins().ishl_imm_s(x, i64::from(32 - bits));
                    self.b.ins().sshr_imm_s(s, i64::from(32 - bits))
                } else {
                    x
                };
                self.wr(dst, r);
                self.set_zn32(r);
                self.set_flag_const(F_AC0, false);
                let z = self.c32(0);
                self.set_v(z);
            }
            Plan::BitMod { dst, a, bit, kind } => {
                let x = self.rd(a);
                let n = self.rd(bit);
                let n = self.b.ins().band_imm_s(n, 31);
                let one = self.c32(1);
                let m = self.b.ins().ishl(one, n);
                let r = match kind {
                    BitKind::Set => self.b.ins().bor(x, m),
                    BitKind::Clr => {
                        let nm = self.b.ins().bnot(m);
                        self.b.ins().band(x, nm)
                    }
                    BitKind::Tgl => self.b.ins().bxor(x, m),
                };
                self.wr(dst, r);
                self.set_zn32(r);
                self.set_flag_const(F_AC0, false);
                let z = self.c32(0);
                self.set_v(z);
            }
            Plan::BitTst { a, bit, neg } => {
                let x = self.rd(a);
                let n = self.rd(bit);
                let n = self.b.ins().band_imm_s(n, 31);
                let s = self.b.ins().ushr(x, n);
                let bitv = self.b.ins().band_imm_s(s, 1);
                let r = if neg {
                    self.b.ins().bxor_imm_s(bitv, 1)
                } else {
                    bitv
                };
                self.set_flag(F_CC, r);
            }
            Plan::PtrAdd { dst, a, b, shift } => {
                let x = self.rd(a);
                let y = self.rd(b);
                let mut r = self.b.ins().iadd(x, y);
                if shift > 0 {
                    r = self.b.ins().ishl_imm_s(r, i64::from(shift));
                }
                self.wr(dst, r);
            }
            Plan::PtrAddShifted { dst, a, b, shift } => {
                let x = self.rd(a);
                let y = self.rd(b);
                let y = self.b.ins().ishl_imm_s(y, i64::from(shift));
                let r = self.b.ins().iadd(x, y);
                self.wr(dst, r);
            }
            Plan::PtrSub { dst, a, b } => {
                let x = self.rd(a);
                let y = self.rd(b);
                let r = self.b.ins().isub(x, y);
                self.wr(dst, r);
            }
            Plan::PtrShift { dst, a, left, n } => {
                let x = self.rd(a);
                let r = if left {
                    self.b.ins().ishl_imm_s(x, i64::from(n))
                } else {
                    self.b.ins().ushr_imm_s(x, i64::from(n))
                };
                self.wr(dst, r);
            }
            Plan::DagMod { n, post } => {
                let v = self.post_new(post);
                let off = (offset_of!(Regs, i) + 4 * n) as i32;
                self.st(v, off);
            }
            Plan::Mul { dst, a, b } => {
                let x = self.rd(a);
                let y = self.rd(b);
                let r = self.b.ins().imul(x, y);
                self.wr(dst, r);
            }
            Plan::Mult32 { dst, a, b, mmod } => {
                // Inline (`emit::mac`); `helpers::h_mult32` is the reference.
                let r = |n: u8| Loc::Off((offset_of!(Regs, r) + 4 * n as usize) as u32);
                let x = self.load_loc(r(a));
                let y = self.load_loc(r(b));
                let (lo, v) = self.mult32_v(x, y, u32::from(mmod & 15));
                self.store_loc(r(dst), lo);
                self.set_v(v);
            }
            Plan::Rot32 { dst, a, n } => {
                // The 33-bit value CC:a rotated left by k = n (n >= 0) or 33 + n (n < 0), as
                // `shift::rot32`'s n single-bit steps.
                let x = self.rd(a);
                let cc = self.flag(F_CC);
                let x = self.b.ins().uextend(I64, x);
                let c = self.b.ins().uextend(I64, cc);
                let c = self.b.ins().ishl_imm_s(c, 32);
                let v = self.b.ins().bor(x, c);
                let k = match n {
                    Opnd::Imm(i) => {
                        let n = (i as i32).clamp(-32, 32);
                        self.c64(i64::from(if n < 0 { n + 33 } else { n }))
                    }
                    m => {
                        // `shift::magnitude6`: the low six bits, signed (-32 to 31).
                        let m = self.rd(m);
                        let m = self.b.ins().ishl_imm_s(m, 26);
                        let m = self.b.ins().sshr_imm_s(m, 26);
                        let neg = self.b.ins().icmp_imm_s(IntCC::SignedLessThan, m, 0);
                        let m33 = self.b.ins().iadd_imm_s(m, 33);
                        let k = self.b.ins().select(neg, m33, m);
                        self.b.ins().uextend(I64, k)
                    }
                };
                let l = self.b.ins().ishl(v, k);
                let k33 = self.c64(33);
                let rk = self.b.ins().isub(k33, k);
                let r = self.b.ins().ushr(v, rk);
                let rot = self.b.ins().bor(l, r);
                let res = self.b.ins().ireduce(I32, rot);
                let nc = self.b.ins().ushr_imm_s(rot, 32);
                let nc = self.b.ins().ireduce(I32, nc);
                let nc = self.b.ins().band_imm_s(nc, 1);
                self.wr(dst, res);
                self.set_flag(F_CC, nc);
            }
            Plan::Extract {
                dst,
                a,
                pat,
                signed,
            } => {
                // `shift::extract`: bits 12:8 of the pattern the field's LSB, bits 4:0 its
                // length; a zero length gives 0 (the mask (1 << 0) - 1 and, signed, a shift by
                // 32 that is a shift by 0 on I32).
                let x = self.rd(a);
                let p = self.rd(pat);
                let pos = self.b.ins().ushr_imm_s(p, 8);
                let pos = self.b.ins().band_imm_s(pos, 0x1f);
                let len = self.b.ins().band_imm_s(p, 0x1f);
                let f = self.b.ins().ushr(x, pos);
                let one = self.c32(1);
                let m = self.b.ins().ishl(one, len);
                let m = self.b.ins().isub(m, one);
                let f = self.b.ins().band(f, m);
                let r = if signed {
                    let k32 = self.c32(32);
                    let sh = self.b.ins().isub(k32, len);
                    let t = self.b.ins().ishl(f, sh);
                    self.b.ins().sshr(t, sh)
                } else {
                    f
                };
                self.wr(dst, r);
                self.set_zn32(r);
                self.set_flag_const(F_AC0, false);
                let zero = self.c32(0);
                self.set_v(zero);
            }
            Plan::Mac { word, kind } => {
                if self.mac_inline(word, kind) {
                    return;
                }
                self.snap_all();
                self.flush_flags();
                let f = self.c64(self.env.h_mac as i64);
                let w = self.c32(word);
                let k = self.c32(u32::from(kind));
                let r = self.regs();
                self.b.ins().call_indirect(self.env.sig_mac, f, &[r, w, k]);
                self.reset_flags();
            }
            Plan::Pack { dst, a, b } => {
                let h = self.rd(a);
                let l = self.rd(b);
                let h = self.b.ins().ishl_imm_s(h, 16);
                let r = self.b.ins().bor(h, l);
                self.wr(dst, r);
            }
            Plan::LShift16Imm { dst, a, n } => {
                let x = self.rd(a);
                let r = if !(-15..=15).contains(&n) {
                    self.c32(0)
                } else if n >= 0 {
                    let y = self.b.ins().ishl_imm_s(x, i64::from(n));
                    self.b.ins().band_imm_s(y, 0xffff)
                } else {
                    self.b.ins().ushr_imm_s(x, i64::from(-n))
                };
                self.wr(dst, r);
                self.set_zn16(r);
                let zero = self.c32(0);
                self.set_v(zero);
            }
            Plan::AShift16Imm { dst, a, n, sat } => {
                // `shift::ashift16` for a constant `n`.
                let x = self.rd(a);
                let zero = self.c32(0);
                let (r, ov) = if n == 0 {
                    (x, zero)
                } else if n < 0 {
                    let k = i64::from((-n).min(15));
                    let s = self.b.ins().ishl_imm_s(x, 16);
                    let s = self.b.ins().sshr_imm_s(s, 16 + k);
                    (self.b.ins().band_imm_s(s, 0xffff), zero)
                } else {
                    let s = self.b.ins().ishl_imm_s(x, 16);
                    let s = self.b.ins().sshr_imm_s(s, 16);
                    let (r, ov) = if n >= 16 {
                        // Every bit shifted out: overflow unless the value is 0.
                        let ov = self.b.ins().icmp_imm_s(IntCC::NotEqual, s, 0);
                        (zero, self.bool32(ov))
                    } else {
                        // The bits shifted out and the new sign: all equal, or overflow.
                        let kept = self.b.ins().sshr_imm_s(s, i64::from(15 - n));
                        let k1 = self.b.ins().iadd_imm_s(kept, 1);
                        let ov = self.b.ins().icmp_imm_s(IntCC::UnsignedGreaterThan, k1, 1);
                        let y = self.b.ins().ishl_imm_s(x, i64::from(n));
                        (self.b.ins().band_imm_s(y, 0xffff), self.bool32(ov))
                    };
                    let r = if sat {
                        let neg = self.b.ins().ushr_imm_s(x, 15);
                        let neg = self.b.ins().band_imm_s(neg, 1);
                        let lim = self.b.ins().iadd_imm_s(neg, 0x7fff);
                        self.b.ins().select(ov, lim, r)
                    } else {
                        r
                    };
                    (r, ov)
                };
                self.wr(dst, r);
                self.set_zn16(r);
                self.set_v(ov);
            }
            Plan::AShift16By { dst, a, n, sat } => {
                // `shift::ashift16` by -32 to 31, in 64 bits: a left shift loses nothing there,
                // so it overflows where the low half does not hold it.
                let x = self.rd(a);
                let m = self.rd(n);
                let x = self.b.ins().ireduce(types::I16, x);
                let x = self.b.ins().sextend(I64, x);
                let m = self.b.ins().ishl_imm_s(m, 26);
                let m = self.b.ins().sshr_imm_s(m, 26);
                let neg = self.b.ins().icmp_imm_s(IntCC::SignedLessThan, m, 0);
                let zero = self.c32(0);
                let k = self.b.ins().isub(zero, m);
                let left = self.b.ins().ishl(x, m);
                let right = self.b.ins().sshr(x, k);
                let r = self.b.ins().select(neg, right, left);
                let low = self.b.ins().ireduce(types::I16, r);
                let back = self.b.ins().sextend(I64, low);
                let ov = self.b.ins().icmp(IntCC::NotEqual, r, back);
                let r = self.b.ins().uextend(I32, low);
                let r = if sat {
                    let s = self.b.ins().ushr_imm_s(x, 63);
                    let s = self.b.ins().ireduce(I32, s);
                    let lim = self.b.ins().iadd_imm_s(s, 0x7fff);
                    self.b.ins().select(ov, lim, r)
                } else {
                    r
                };
                self.wr(dst, r);
                self.set_zn16(r);
                self.set_v_bool(ov);
            }
            Plan::AddSubVec16 {
                dst,
                a,
                b,
                sub_hi,
                sub_lo,
                sat,
                cross,
            } => {
                let x = self.rd(a);
                let y = self.rd(b);
                let xh = self.b.ins().ushr_imm_s(x, 16);
                let yh = self.b.ins().ushr_imm_s(y, 16);
                let xl = self.b.ins().band_imm_s(x, 0xffff);
                let yl = self.b.ins().band_imm_s(y, 0xffff);
                let (h, ch, oh) = self.add16_parts(xh, yh, sub_hi, sat);
                let (l, cl, ol) = self.add16_parts(xl, yl, sub_lo, sat);
                let (u, w) = if cross { (l, h) } else { (h, l) };
                let u = self.b.ins().ishl_imm_s(u, 16);
                let r = self.b.ins().bor(u, w);
                self.wr(dst, r);
                // `flag_zn16_any(&[h, l])`.
                let zh = self.b.ins().icmp_imm_s(IntCC::Equal, h, 0);
                let zl = self.b.ins().icmp_imm_s(IntCC::Equal, l, 0);
                let z = self.b.ins().bor(zh, zl);
                self.set_flag_bool(F_AZ, z);
                let n = self.b.ins().bor(h, l);
                let n = self.b.ins().ushr_imm_s(n, 15);
                let n = self.b.ins().band_imm_s(n, 1);
                self.set_flag(F_AN, n);
                self.set_flag_bool(F_AC0, cl);
                self.set_flag_bool(F_AC1, ch);
                let v = self.b.ins().bor(oh, ol);
                self.set_v(v);
            }
            Plan::ShiftImm { dst, a, n, kind } => self.shift_imm(dst, a, n, kind),
            Plan::ShiftReg { dst, m, kind } => self.shift_reg(dst, m, kind),
            Plan::Cmp { a, b, kind, flags } => {
                let x = self.rd(a);
                let y = self.rd(b);
                let cc = match kind {
                    CmpKind::Eq => IntCC::Equal,
                    CmpKind::Lt => IntCC::SignedLessThan,
                    CmpKind::Le => IntCC::SignedLessThanOrEqual,
                    CmpKind::LtU => IntCC::UnsignedLessThan,
                    CmpKind::LeU => IntCC::UnsignedLessThanOrEqual,
                };
                let c = self.b.ins().icmp(cc, x, y);
                self.set_flag_bool(F_CC, c);
                if flags {
                    let d = self.b.ins().isub(x, y);
                    self.set_zn32(d);
                    let carry = self.b.ins().icmp(IntCC::UnsignedGreaterThanOrEqual, x, y);
                    self.set_flag_bool(F_AC0, carry);
                }
            }
            Plan::CcToReg { dst, neg } => {
                let cc = self.flag(F_CC);
                let v = if neg {
                    self.b.ins().bxor_imm_s(cc, 1)
                } else {
                    cc
                };
                self.wr(dst, v);
            }
            Plan::CcFromReg { src } => {
                let x = self.rd(src);
                let c = self.b.ins().icmp_imm_s(IntCC::NotEqual, x, 0);
                self.set_flag_bool(F_CC, c);
            }
            Plan::CcStat { bit, op } => {
                // A lazily kept flag through `flag`; any other bit from the ASTAT word, which no
                // compiled operation writes (it is reloaded after a slow call). The copies
                // (AC0_COPY, V_COPY) are written with their flags and read from the word only
                // when the block has not written them.
                let b = match F_BIT.iter().position(|&x| x == u32::from(bit)) {
                    Some(f) => self.flag(f),
                    None => {
                        let copy = F_COPY
                            .iter()
                            .position(|&m| m == 1 << bit)
                            .filter(|_| self.flags.written & (1 << bit) != 0);
                        match copy {
                            Some(f) => self.flag(f),
                            None => {
                                let a = self.astat_in();
                                let v = self.b.ins().ushr_imm_s(a, i64::from(bit));
                                self.b.ins().band_imm_s(v, 1)
                            }
                        }
                    }
                };
                let cc = self.flag(F_CC);
                let r = match op {
                    1 => self.b.ins().bor(cc, b),
                    2 => self.b.ins().band(cc, b),
                    3 => self.b.ins().bxor(cc, b),
                    _ => b,
                };
                self.set_flag(F_CC, r);
            }
            Plan::CcNot => {
                let cc = self.flag(F_CC);
                let v = self.b.ins().bxor_imm_s(cc, 1);
                self.set_flag(F_CC, v);
            }
            Plan::Load {
                dst,
                addr,
                width,
                signed,
            } => {
                let (a, post) = self.address(addr);
                let raw = self.mem_load(a, width);
                // The new pointer from the registers after the access, before the destination
                // is written (which may be the pointer): nothing crosses the helper call.
                let post = self.post_value(post);
                let v = if signed && width < 4 {
                    let s = self.b.ins().ishl_imm_s(raw, i64::from(32 - 8 * width));
                    self.b.ins().sshr_imm_s(s, i64::from(32 - 8 * width))
                } else {
                    raw
                };
                self.wr(dst, v);
                self.apply_post(post);
            }
            Plan::Store { src, addr, width } => {
                let (a, post) = self.address(addr);
                let v = self.rd(src);
                let v = if width < 4 {
                    self.b.ins().band_imm_s(v, (1i64 << (8 * width)) - 1)
                } else {
                    v
                };
                self.mem_store(a, width, v);
                let post = self.post_value(post);
                self.apply_post(post);
            }
            // Registers are read again after each access rather than kept across its slow
            // path's helper call: the access changes none of them.
            Plan::Push { src } => {
                let v = self.rd(src);
                self.push_value(v);
            }
            Plan::Pop { dst } => {
                let sp = self.load_loc(Loc::Off(offset_of!(Regs, sp) as u32));
                let v = self.mem_load(sp, 4);
                let sp = self.load_loc(Loc::Off(offset_of!(Regs, sp) as u32));
                let nsp = self.b.ins().iadd_imm_s(sp, 4);
                self.st(nsp, offset_of!(Regs, sp) as i32);
                self.wr(dst, v);
            }
            Plan::PushSys { r } => {
                let v = match r {
                    // ASTAT as `Interp::val` reads it: the word with the flags the block wrote.
                    SysReg::Astat => match self.flush_flags() {
                        Some(w) => w,
                        None => self.astat_in(),
                    },
                    SysReg::Reti => {
                        self.nesting(false);
                        self.ld(I32, offset_of!(Regs, reti) as i32)
                    }
                };
                self.push_value(v);
            }
            Plan::PopSys { r: SysReg::Reti } => {
                self.nesting(true);
                let dst = Opnd::Reg(Loc::Off(offset_of!(Regs, reti) as u32));
                self.simple(Plan::Pop { dst });
            }
            Plan::PopSys { r: SysReg::Astat } => {
                let sp = self.load_loc(Loc::Off(offset_of!(Regs, sp) as u32));
                let v = self.mem_load(sp, 4);
                let sp = self.load_loc(Loc::Off(offset_of!(Regs, sp) as u32));
                let nsp = self.b.ins().iadd_imm_s(sp, 4);
                self.st(nsp, offset_of!(Regs, sp) as i32);
                // The whole word: every flag is read from it again, none is pending a flush.
                self.st(v, offset_of!(Regs, astat) as i32);
                self.b.def_var(self.st.astat, v);
                self.flags.have = 0;
                self.flags.written = 0;
            }
            Plan::AqFromCc { op } => {
                let cc = self.flag(F_CC);
                let aq = self.flag(F_AQ);
                let r = match op {
                    1 => self.b.ins().bor(aq, cc),
                    2 => self.b.ins().band(aq, cc),
                    3 => self.b.ins().bxor(aq, cc),
                    _ => cc,
                };
                self.set_flag(F_AQ, r);
            }
            Plan::ShiftBy {
                dst,
                a,
                n,
                arith,
                sat,
            } => self.shift_by(dst, a, n, arith, sat),
            Plan::SignBits { dst, a, half } => {
                // `shift::signbits32` is the count of bits after the sign equal to it (31 for
                // 0 and -1), which is `cls`; `signbits16` that of the sign-extended half less 16.
                let x = self.rd(a);
                let r = if half {
                    let x = self.b.ins().ishl_imm_s(x, 16);
                    let x = self.b.ins().sshr_imm_s(x, 16);
                    let c = self.b.ins().cls(x);
                    self.b.ins().iadd_imm_s(c, -16)
                } else {
                    self.b.ins().cls(x)
                };
                self.wr(dst, r);
            }
            Plan::AccMov { dst, src } => {
                let v = self.load_acc(src);
                self.st(v, Self::acc_off(dst));
            }
            Plan::AccShift { acc, n } => {
                let v = self.load_acc(acc);
                let v = self.b.ins().band_imm_u(v, ACC_BITS);
                let k = i64::from(n.unsigned_abs());
                let r = if n >= 0 {
                    let r = self.b.ins().ishl_imm_u(v, k);
                    self.b.ins().band_imm_u(r, ACC_BITS)
                } else {
                    self.b.ins().ushr_imm_u(v, k)
                };
                self.st(r, Self::acc_off(acc));
                self.set_zn40(r);
                self.set_flag_const(if acc == 0 { F_AV0 } else { F_AV1 }, false);
            }
            Plan::AccAdd => {
                // Bit 39 of each at bit 63, so that a 64-bit sum overflows where the 40-bit one
                // does.
                let (a, b) = (self.load_acc(0), self.load_acc(1));
                let a = self.b.ins().ishl_imm_u(a, 24);
                let b = self.b.ins().ishl_imm_u(b, 24);
                let s = self.b.ins().iadd(a, b);
                let carry = self.b.ins().icmp(IntCC::UnsignedLessThan, s, a);
                let p = self.b.ins().bxor(a, s);
                let q = self.b.ins().bxor(b, s);
                let m = self.b.ins().band(p, q);
                let ov = self.b.ins().icmp_imm_s(IntCC::SignedLessThan, m, 0);
                let sign = self.b.ins().sshr_imm_u(a, 63);
                let lim = self.b.ins().bxor_imm_s(sign, i64::MAX);
                let r = self.b.ins().select(ov, lim, s);
                let r = self.b.ins().ushr_imm_u(r, 24);
                self.st(r, Self::acc_off(0));
                self.set_zn40(r);
                self.set_flag_bool(F_AC0, carry);
                let ov = self.bool32(ov);
                self.set_flag(F_AV0, ov);
                let was = self.flag(F_AV0S);
                let sticky = self.b.ins().bor(was, ov);
                self.set_flag(F_AV0S, sticky);
            }
            Plan::PushMulti { d, p } => {
                let r = offset_of!(Regs, r) as u32;
                let pr = offset_of!(Regs, p) as u32;
                for k in d..8 {
                    let src = Opnd::Reg(Loc::Off(r + 4 * u32::from(k)));
                    self.simple(Plan::Push { src });
                }
                for k in p..6 {
                    let src = Opnd::Reg(Loc::Off(pr + 4 * u32::from(k)));
                    self.simple(Plan::Push { src });
                }
            }
            Plan::PopMulti { d, p } => {
                let r = offset_of!(Regs, r) as u32;
                let pr = offset_of!(Regs, p) as u32;
                for k in (p..6).rev() {
                    let dst = Opnd::Reg(Loc::Off(pr + 4 * u32::from(k)));
                    self.simple(Plan::Pop { dst });
                }
                for k in (d..8).rev() {
                    let dst = Opnd::Reg(Loc::Off(r + 4 * u32::from(k)));
                    self.simple(Plan::Pop { dst });
                }
            }
            Plan::Cli { dst } => {
                let im = offset_of!(Regs, imask) as i32;
                let v = self.ld(I32, im);
                self.wr(dst, v);
                let z = self.c32(0);
                self.st(z, im);
            }
            Plan::Sti { src } => {
                let v = self.rd(src);
                self.st(v, offset_of!(Regs, imask) as i32);
            }
            Plan::Link { frame } => {
                let spo = offset_of!(Regs, sp) as u32;
                let sp = self.load_loc(Loc::Off(spo));
                let rets = self.load_loc(Loc::Off(offset_of!(Regs, rets) as u32));
                let a1 = self.b.ins().iadd_imm_s(sp, -4);
                self.mem_store(a1, 4, rets);
                let sp = self.load_loc(Loc::Off(spo));
                let fp = self.load_loc(Loc::Off(offset_of!(Regs, fp) as u32));
                let a2 = self.b.ins().iadd_imm_s(sp, -8);
                self.mem_store(a2, 4, fp);
                let sp = self.load_loc(Loc::Off(spo));
                let a2 = self.b.ins().iadd_imm_s(sp, -8);
                self.st(a2, offset_of!(Regs, fp) as i32);
                let nsp = self.b.ins().iadd_imm_s(a2, -i64::from(frame));
                self.st(nsp, spo as i32);
            }
            Plan::Unlink => {
                // The first load's value crosses the second's call in `Ctx::spill`.
                let fpo = offset_of!(Regs, fp) as u32;
                let fp = self.load_loc(Loc::Off(fpo));
                let nfp = self.mem_load(fp, 4);
                let spill = offset_of!(Ctx, spill) as i32 + 8;
                let c = self.ctx();
                self.b.ins().store(mf(), nfp, c, spill);
                let fp = self.load_loc(Loc::Off(fpo));
                let a2 = self.b.ins().iadd_imm_s(fp, 4);
                let rets = self.mem_load(a2, 4);
                let fp = self.load_loc(Loc::Off(fpo));
                let c = self.ctx();
                let nfp = self.b.ins().load(I32, mf(), c, spill);
                self.st(nfp, fpo as i32);
                self.st(rets, offset_of!(Regs, rets) as i32);
                let nsp = self.b.ins().iadd_imm_s(fp, 8);
                self.st(nsp, offset_of!(Regs, sp) as i32);
            }
            Plan::Cache { ptr } => {
                if let Some(l) = ptr {
                    let v = self.load_loc(l);
                    let r = self.b.ins().iadd_imm_s(v, 32);
                    self.store_loc(l, r);
                }
            }
            Plan::Lsetup {
                unit,
                top,
                bottom,
                count,
                skip: _,
            } => {
                let t = self.c32(top);
                self.st(t, (offset_of!(Regs, lt) + 4 * unit) as i32);
                let bo = self.c32(bottom);
                self.st(bo, (offset_of!(Regs, lb) + 4 * unit) as i32);
                let c = match count {
                    Count::Keep => None,
                    Count::Imm(v) => Some(self.c32(v)),
                    Count::Reg(l, half) => {
                        let v = self.load_loc(l);
                        Some(if half {
                            self.b.ins().ushr_imm_s(v, 1)
                        } else {
                            v
                        })
                    }
                };
                if let Some(c) = c {
                    self.st(c, (offset_of!(Regs, lc) + 4 * unit) as i32);
                }
            }
            // The flat mode's IDLE, a no-op; `RAISE` and the others are emitted by `insn`.
            Plan::Idle => {}
            Plan::BrCc { .. }
            | Plan::Jump { .. }
            | Plan::Call { .. }
            | Plan::Rts
            | Plan::Rti
            | Plan::Raise { .. } => {
                unreachable!("control flow and system calls are emitted by `insn`")
            }
        }
    }

    /// `[--SP] = v` (Push, PRM p. 8-150): the store, then SP; SP is read again after the
    /// access rather than kept across its slow path's helper call.
    fn push_value(&mut self, v: Value) {
        let sp = self.load_loc(Loc::Off(offset_of!(Regs, sp) as u32));
        let nsp = self.b.ins().iadd_imm_s(sp, -4);
        self.mem_store(nsp, 4, v);
        let sp = self.load_loc(Loc::Off(offset_of!(Regs, sp) as u32));
        let nsp = self.b.ins().iadd_imm_s(sp, -4);
        self.st(nsp, offset_of!(Regs, sp) as i32);
    }

    /// IPEND[4] before an instruction that reads RETI (`disable` false: nesting enabled) or
    /// writes it (true), as `exec_slot` changes it before the operation (PRM p. 4-36); it stays
    /// changed when the operation's access then faults, as in the interpreter.
    fn nesting(&mut self, disable: bool) {
        let off = offset_of!(Regs, ipend) as i32;
        let p = self.ld(I32, off);
        let p = if disable {
            self.b.ins().bor_imm_s(p, i64::from(DISABLE))
        } else {
            self.b.ins().band_imm_s(p, i64::from(!DISABLE as i32))
        };
        self.st(p, off);
    }

    /// `h_sys(ctx, op, n)` for instruction `i`, with the flags, cycles and budget stored before
    /// it as for a memory helper; it changes neither ASTAT nor CYCLES.
    fn call_sys(&mut self, i: usize, op: u32, n: u32) {
        self.flush_flags();
        self.store_cyc_at(i);
        self.spill_budget(i);
        let f = self.c64(self.env.h_sys as i64);
        let a = self.c32(op);
        let b = self.c32(n);
        let ctx = self.ctx();
        self.b
            .ins()
            .call_indirect(self.env.sig_entry, f, &[ctx, a, b]);
        self.after_call(i, false);
    }

    /// `ASHIFT x BY n` / `LSHIFT x BY n` (`exec_shift32` through `shift_dir_amount`): the count
    /// is `shift::magnitude6` of `n`, -32 to 31. `shift::ashift32`: left by k (0 to 31) with V
    /// when the bits shifted out and the new sign are not all equal to the old sign, saturated
    /// to the old sign's limit with `sat`; right by min(-k, 31) with sign fill. `lshift32`:
    /// left by k, right by -k (32 gives 0). AZ/AN of the result; V the overflow (VS sticky) or
    /// cleared; AC0 untouched.
    /// The halves of `x`, high then low, each sign-extended.
    fn halves_signed(&mut self, x: Value) -> (Value, Value) {
        let h = self.b.ins().sshr_imm_s(x, 16);
        let l = self.b.ins().ishl_imm_s(x, 16);
        (h, self.b.ins().sshr_imm_s(l, 16))
    }

    /// `v`, at most 0x8000, saturated to 0x7fff, and whether it was.
    fn sat16_top(&mut self, v: Value) -> (Value, Value) {
        let ov = self.b.ins().icmp_imm_s(IntCC::Equal, v, 0x8000);
        let top = self.c32(0x7fff);
        (self.b.ins().select(ov, top, v), ov)
    }

    /// Whether `a` or `b` is 0.
    fn either_zero(&mut self, a: Value, b: Value) -> Value {
        let a = self.b.ins().icmp_imm_s(IntCC::Equal, a, 0);
        let b = self.b.ins().icmp_imm_s(IntCC::Equal, b, 0);
        self.b.ins().bor(a, b)
    }

    /// Write the halves `h` and the low 16 bits of `l` to the register `dst`.
    fn wr_halves(&mut self, dst: Opnd, h: Value, l: Value) {
        let h = self.b.ins().ishl_imm_s(h, 16);
        let l = self.b.ins().band_imm_s(l, 0xffff);
        let r = self.b.ins().bor(h, l);
        self.wr(dst, r);
    }

    fn shift_by(&mut self, dst: Opnd, a: Opnd, n: Opnd, arith: bool, sat: bool) {
        let x = self.rd(a);
        let m = self.rd(n);
        let m = self.b.ins().ishl_imm_s(m, 26);
        let m = self.b.ins().sshr_imm_s(m, 26);
        let neg = self.b.ins().icmp_imm_s(IntCC::SignedLessThan, m, 0);
        let zero = self.c32(0);
        let negm = self.b.ins().isub(zero, m);
        let kl = self.b.ins().band_imm_s(m, 31);
        let left = self.b.ins().ishl(x, kl);
        let (r, ov) = if arith {
            let k31 = self.c32(31);
            let kr = self.b.ins().umin(negm, k31);
            let right = self.b.ins().sshr(x, kr);
            // The bits shifted out and the new sign: x >> (31 - k), all zeros or all ones.
            let sh = self.b.ins().isub(k31, kl);
            let kept = self.b.ins().sshr(x, sh);
            let kept1 = self.b.ins().iadd_imm_s(kept, 1);
            let ovf = self
                .b
                .ins()
                .icmp_imm_s(IntCC::UnsignedGreaterThan, kept1, 1);
            let left = if sat {
                let xneg = self.b.ins().icmp_imm_s(IntCC::SignedLessThan, x, 0);
                let lo = self.c32(0x8000_0000);
                let hi = self.c32(0x7fff_ffff);
                let lim = self.b.ins().select(xneg, lo, hi);
                self.b.ins().select(ovf, lim, left)
            } else {
                left
            };
            let r = self.b.ins().select(neg, right, left);
            (r, Some(self.b.ins().band_not(ovf, neg)))
        } else {
            let x64 = self.b.ins().uextend(I64, x);
            let k64 = self.b.ins().uextend(I64, negm);
            let right = self.b.ins().ushr(x64, k64);
            let right = self.b.ins().ireduce(I32, right);
            (self.b.ins().select(neg, right, left), None)
        };
        self.wr(dst, r);
        self.set_zn32(r);
        match ov {
            Some(ov) => self.set_v_bool(ov),
            None => self.set_v(zero),
        }
    }

    fn alu32(&mut self, dst: Opnd, a: Opnd, b: Opnd, op: AluOp, sat: bool) {
        let x = self.rd(a);
        let y = self.rd(b);
        match op {
            AluOp::Add | AluOp::Sub => {
                let add = op == AluOp::Add;
                let r = if add {
                    self.b.ins().iadd(x, y)
                } else {
                    self.b.ins().isub(x, y)
                };
                let carry = if add {
                    self.b.ins().icmp(IntCC::UnsignedLessThan, r, x)
                } else {
                    self.b.ins().icmp(IntCC::UnsignedGreaterThanOrEqual, x, y)
                };
                let ov = if add {
                    let p = self.b.ins().bxor(x, r);
                    let q = self.b.ins().bxor(y, r);
                    let m = self.b.ins().band(p, q);
                    self.b.ins().ushr_imm_s(m, 31)
                } else {
                    let p = self.b.ins().bxor(x, y);
                    let q = self.b.ins().bxor(x, r);
                    let m = self.b.ins().band(p, q);
                    self.b.ins().ushr_imm_s(m, 31)
                };
                let r = if sat {
                    let sign = self.b.ins().sshr_imm_s(x, 31);
                    let lim = self.b.ins().bxor_imm_s(sign, 0x7fff_ffff);
                    self.b.ins().select(ov, lim, r)
                } else {
                    r
                };
                self.wr(dst, r);
                self.set_zn32(r);
                self.set_flag_bool(F_AC0, carry);
                self.set_v(ov);
            }
            AluOp::And | AluOp::Or | AluOp::Xor => {
                let r = match op {
                    AluOp::And => self.b.ins().band(x, y),
                    AluOp::Or => self.b.ins().bor(x, y),
                    _ => self.b.ins().bxor(x, y),
                };
                self.wr(dst, r);
                self.set_zn32(r);
                self.set_flag_const(F_AC0, false);
                let z = self.c32(0);
                self.set_v(z);
            }
        }
    }

    fn add16(&mut self, dst: Opnd, a: Opnd, b: Opnd, sub: bool, sat: bool) {
        let x = self.rd(a);
        let y = self.rd(b);
        let (r, carry, ov) = self.add16_parts(x, y, sub, sat);
        self.wr(dst, r);
        self.set_zn16(r);
        self.set_flag_bool(F_AC0, carry);
        self.set_v(ov);
    }

    /// `alu::add16` / `sub16` of two halves (`I32` 0..0xffff): the result (saturated to 16
    /// bits on overflow when `sat`, as `sat16` of the exact value), the carry (an `I8`, no
    /// borrow for a subtraction) and the overflow (`I32` 0/1).
    fn add16_parts(&mut self, x: Value, y: Value, sub: bool, sat: bool) -> (Value, Value, Value) {
        let full = if sub {
            self.b.ins().isub(x, y)
        } else {
            self.b.ins().iadd(x, y)
        };
        let r = self.b.ins().band_imm_s(full, 0xffff);
        let carry = if sub {
            self.b.ins().icmp(IntCC::UnsignedGreaterThanOrEqual, x, y)
        } else {
            let c = self.b.ins().ushr_imm_s(full, 16);
            self.b.ins().icmp_imm_s(IntCC::NotEqual, c, 0)
        };
        let ov = if sub {
            let p = self.b.ins().bxor(x, y);
            let q = self.b.ins().bxor(x, r);
            let m = self.b.ins().band(p, q);
            let m = self.b.ins().ushr_imm_s(m, 15);
            self.b.ins().band_imm_s(m, 1)
        } else {
            let p = self.b.ins().bxor(x, r);
            let q = self.b.ins().bxor(y, r);
            let m = self.b.ins().band(p, q);
            let m = self.b.ins().ushr_imm_s(m, 15);
            self.b.ins().band_imm_s(m, 1)
        };
        let r = if sat {
            let sign = self.b.ins().ushr_imm_s(x, 15);
            let sign = self.b.ins().band_imm_s(sign, 1);
            let lim = self.b.ins().iadd_imm_s(sign, 0x7fff);
            self.b.ins().select(ov, lim, r)
        } else {
            r
        };
        (r, carry, ov)
    }

    /// Overflow of an arithmetic left shift by `n` (0 < n < 32): bits unlike the sign lost.
    fn asl_overflow(&mut self, x: Value, n: Value) -> Value {
        let k = self.c32(31);
        let k = self.b.ins().isub(k, n);
        let kept = self.b.ins().sshr(x, k);
        let nz = self.b.ins().icmp_imm_s(IntCC::NotEqual, kept, 0);
        let nm = self.b.ins().icmp_imm_s(IntCC::NotEqual, kept, -1);
        let ov = self.b.ins().band(nz, nm);
        self.bool32(ov)
    }

    fn shift_imm(&mut self, dst: Opnd, a: Opnd, n: i32, kind: ShiftKind) {
        let x = self.rd(a);
        let mag = i64::from(n.clamp(0, 31));
        let (r, ov) = match kind {
            ShiftKind::Lsl => (self.b.ins().ishl_imm_s(x, mag), None),
            ShiftKind::Lsr => (self.b.ins().ushr_imm_s(x, mag), None),
            ShiftKind::Asr => (self.b.ins().sshr_imm_s(x, mag), None),
            ShiftKind::Asl { sat } => {
                if mag == 0 {
                    (x, None)
                } else {
                    let nv = self.c32(mag as u32);
                    let ov = self.asl_overflow(x, nv);
                    let sh = self.b.ins().ishl_imm_s(x, mag);
                    let r = if sat {
                        let sign = self.b.ins().sshr_imm_s(x, 31);
                        let lim = self.b.ins().bxor_imm_s(sign, 0x7fff_ffff);
                        self.b.ins().select(ov, lim, sh)
                    } else {
                        sh
                    };
                    (r, Some(ov))
                }
            }
        };
        self.wr(dst, r);
        self.set_zn32(r);
        match ov {
            Some(v) => self.set_v(v),
            None => {
                let z = self.c32(0);
                self.set_v(z);
            }
        }
    }

    fn shift_reg(&mut self, dst: Opnd, m: Opnd, kind: ShiftKind) {
        let x = self.rd(dst);
        let mv = self.rd(m);
        let big = self
            .b
            .ins()
            .icmp_imm_s(IntCC::UnsignedGreaterThanOrEqual, mv, 32);
        let n = self.b.ins().band_imm_s(mv, 31);
        let shifted = match kind {
            ShiftKind::Lsl | ShiftKind::Asl { .. } => self.b.ins().ishl(x, n),
            ShiftKind::Lsr => self.b.ins().ushr(x, n),
            ShiftKind::Asr => self.b.ins().sshr(x, n),
        };
        let zero = self.c32(0);
        // A magnitude of 32 or more gives 0, except `>>>=`, which gives the sign fill
        // (AShift32 table, PRM p. 8-111).
        let fill = match kind {
            ShiftKind::Asr => self.b.ins().sshr_imm_s(x, 31),
            _ => zero,
        };
        let r = self.b.ins().select(big, fill, shifted);
        self.wr(dst, r);
        self.set_zn32(r);
        if matches!(kind, ShiftKind::Asl { .. }) {
            // V: a bit unlike the sign lost (n >= 32: any nonzero value); n == 0: none.
            let nz = self.b.ins().icmp_imm_s(IntCC::NotEqual, x, 0);
            let nz = self.bool32(nz);
            let safe_n = self.b.ins().select(big, zero, n);
            let one = self.c32(1);
            let n1 = self.b.ins().smax(safe_n, one);
            let ov_small = self.asl_overflow(x, n1);
            let is_zero = self.b.ins().icmp_imm_s(IntCC::Equal, mv, 0);
            let ov_small = self.b.ins().select(is_zero, zero, ov_small);
            let ov = self.b.ins().select(big, nz, ov_small);
            self.set_v(ov);
        } else {
            self.set_v(zero);
        }
    }

    /// The address of an access and the pointer update to compute after it ([`Self::post_value`]).
    fn address(&mut self, a: AddrPlan) -> (Value, Option<(Loc, Post)>) {
        let sp = Loc::Off(offset_of!(Regs, sp) as u32);
        match a {
            AddrPlan::Plain(o) => (self.rd(o), None),
            AddrPlan::Post(ptr, post) => (self.load_loc(ptr), Some((ptr, post))),
            AddrPlan::Offset(x, y) => {
                let a = self.rd(x);
                let b = self.rd(y);
                (self.b.ins().iadd(a, b), None)
            }
            AddrPlan::FpMinus(k) => {
                let fp = self.load_loc(Loc::Off(offset_of!(Regs, fp) as u32));
                (self.b.ins().iadd_imm_s(fp, -i64::from(k)), None)
            }
            AddrPlan::Push => {
                let v = self.load_loc(sp);
                let a = self.b.ins().iadd_imm_s(v, -4);
                (a, Some((sp, Post::Plain(sp, -4))))
            }
            AddrPlan::Pop => (self.load_loc(sp), Some((sp, Post::Plain(sp, 4)))),
        }
    }

    /// The pointer update of an access, from the registers as they stand after it.
    fn post_value(&mut self, post: Option<(Loc, Post)>) -> Option<(Loc, Value)> {
        let (l, p) = post?;
        Some((l, self.post_new(p)))
    }

    /// The new pointer value of a post-modify.
    fn post_new(&mut self, post: Post) -> Value {
        match post {
            Post::Plain(l, d) => {
                let v = self.load_loc(l);
                self.b.ins().iadd_imm_s(v, i64::from(d))
            }
            Post::PlainReg(l, m) => {
                let v = self.load_loc(l);
                let mv = self.load_loc(m);
                self.b.ins().iadd(v, mv)
            }
            Post::Dag(n, d) => {
                let i = self.load_loc(Loc::Off((offset_of!(Regs, i) + 4 * n) as u32));
                self.dag(i, Dm::Imm(d), n)
            }
            Post::DagReg(n, ml) => {
                let i = self.load_loc(Loc::Off((offset_of!(Regs, i) + 4 * n) as u32));
                let m = self.load_loc(ml);
                self.dag(i, Dm::Reg(m), n)
            }
        }
    }

    fn apply_post(&mut self, post: Option<(Loc, Value)>) {
        if let Some((l, v)) = post {
            self.store_loc(l, v);
        }
    }
}

/// A DAG modify amount: a constant (its sign known) or an M register's value.
#[derive(Clone, Copy)]
enum Dm {
    Imm(i32),
    Reg(Value),
}

fn next_copy(n: &Next) -> Next {
    match n {
        Next::Static(a) => Next::Static(*a),
        Next::Dynamic(v) => Next::Dynamic(*v),
    }
}
