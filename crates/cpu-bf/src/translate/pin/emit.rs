//! The fixed-mapping emitter of the pinned tier (`mod.rs` has the register assignment and the
//! two forms). Every operation mirrors `translate::emit` (Cranelift), which mirrors
//! `interp::exec`; the PRM pages are named there. An instruction this emitter does not compile
//! (a slow one, a plan or operand it does not take) runs through the call-out
//! ([`super::p_insn`]), as does a compiled one whose access misses the map; only a block shape
//! it does not take makes the whole block uncovered (`None`), and the block then runs on the
//! Cranelift tier.
//!
//! **Flags.** AZ, AN, AC0 and V are the host Z, N, C and V at every instruction boundary where
//! code may leave (before an instruction that can exit, and at the block's end); between those,
//! a flag no later instruction of the block reads before redefining it may hold anything
//! (`live`). Each operation picks its sequence from the flags live after it: the host's
//! flag-setting forms where they give the guest's flags (`adds`, `subs`, `ands`/`tst`, `cmp`,
//! `adcs`), `ccmp` to set N and Z with C kept, and a cold `mrs`/`msr` merge for the rest.
//! Overflow and saturation take cold paths (`b.vs`, `cbnz`), which also set VS in x8.

use std::mem::offset_of;

use cpu_api::Regs;

use super::asm::{Asm, Cond, Ext, Label, Mem, Sh, R, SP, ZR};
use super::{BlockIn, Frame, Stubs, PI_MISS, PI_PRICED};
use crate::translate::ctx::{Ctx, Decoded, EXIT_BUDGET, EXIT_EVENT, EXIT_OK, EXIT_STOP};
use crate::translate::map;
use crate::translate::plan::{
    AddrPlan, AluOp, BitKind, CmpKind, Count, Loc, Opnd, Plan, Post, ShiftKind, SysReg, Tgt,
};
use crate::translate::timed::{TICK, UNIT};

mod held;

/// Host registers of R0-R7, P0-P5, SP, FP.
pub const RMAP: [R; 16] = [
    19, 20, 21, 22, 23, 24, 25, 26, 27, 28, 9, 10, 11, 12, 13, 14,
];
pub const REGS: R = 15;
pub const ARENA: R = 5;
pub const MAP: R = 6;
pub const BUD: R = 7;
pub const AST: R = 8;
/// Temporaries any sequence may clobber after reading its operands.
const T0: R = 16;
const T1: R = 17;
/// Value scratch, allocated per instruction. x30 is free inside pinned code (the trampoline and
/// the exit thunk keep the host's return address in the frame, the call-out thunk its own): a
/// `bl` clobbers it, and every `bl` (a call-out, `p_mac`, `p_entry`) sits where no scratch value
/// is live across it (a whole instruction, or a block end).
const POOL: [R; 6] = [0, 1, 2, 3, 4, 30];
/// All of [`POOL`] free, and the specialised loop's share (x4 holds its LC).
const FREE_ALL: u8 = 0x3f;
const FREE_SPEC: u8 = 0x2f;
/// `rd`'s temporary: allocate one only if the operand needs it.
const LAZY: R = 255;
/// The loop counter of a specialised hardware loop.
const LCREG: R = 4;

const FN: u8 = 8;
const FZ: u8 = 4;
const FC: u8 = 2;
const FV: u8 = 1;
const FALL: u8 = 15;

const B_CC: u32 = 5;
const B_VS: u32 = 25;
const B_AQ: u32 = 6;
const B_AV0: u32 = 16;
const B_AV0S: u32 = 17;
const B_AV1: u32 = 18;
const B_AV1S: u32 = 19;
/// V's bit in x8, stale while translated code runs (V lives in NZCV): a sequence's scratch flag.
const B_VSAT: u32 = 24;
/// NZCV bits.
const N_N: u64 = 1 << 31;
const N_Z: u64 = 1 << 30;
const N_C: u64 = 1 << 29;
const N_V: u64 = 1 << 28;

/// The `Regs` offset of pinned register `k` (R0-R7, P0-P5, SP, FP).
pub fn reg_off(k: usize) -> u32 {
    (match k {
        0..=7 => offset_of!(Regs, r) + 4 * k,
        8..=13 => offset_of!(Regs, p) + 4 * (k - 8),
        14 => offset_of!(Regs, sp),
        _ => offset_of!(Regs, fp),
    }) as u32
}

fn pinned(o: u32) -> Option<R> {
    (0..16).find(|&k| reg_off(k) == o).map(|k| RMAP[k])
}

fn off(f: usize) -> u32 {
    f as u32
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Form {
    Fast,
    Precise,
}

/// Categories of the static count (`Out::counts`).
pub mod cat {
    pub const OP: usize = 0;
    pub const FLAGS: usize = 1;
    pub const ACCOUNT: usize = 2;
    pub const PROBE: usize = 3;
    pub const ACCESS: usize = 4;
    pub const CONTROL: usize = 5;
    pub const LOOP: usize = 6;
    pub const ENTRY: usize = 7;
    pub const NAMES: [&str; 8] = [
        "op", "flags", "account", "probe", "access", "control", "loop", "entry",
    ];
}

pub struct Out {
    /// Hot-section words by category: [generic body, specialised loop body].
    pub counts: [[usize; 8]; 2],
    /// The block has a specialised loop (its body is what repeats).
    pub spec: bool,
    pub words: Vec<u32>,
    /// Hot-section words (diagnostics: the static count).
    pub hot: usize,
    /// (site word, target pc, stub word): branches to patch when the target is compiled.
    pub links: Vec<(usize, u32, usize)>,
    /// Instructions compiled as a call-out.
    pub callouts: usize,
    /// Some data estimate charges the miss price without the recent-line table
    /// (`line_probe` with no scratch register free).
    pub est_fixed: bool,
}

/// An upper bound of the words a block's code takes (the reservation `compile` makes).
pub fn estimate(b: &BlockIn) -> usize {
    // Generous: the reservation is trimmed to the words emitted.
    1000 + 800 * b.insns.len()
}

/// The flags an operation defines and reads (NZCV bits), or `None` when it is not covered.
fn flags_of(p: &Plan) -> Option<(u8, u8)> {
    Some(match *p {
        Plan::Nop
        | Plan::Mov { .. }
        | Plan::MovCond { .. }
        | Plan::PtrAdd { .. }
        | Plan::PtrAddShifted { .. }
        | Plan::PtrSub { .. }
        | Plan::PtrShift { .. }
        | Plan::DagMod { .. }
        | Plan::Mul { .. }
        | Plan::Pack { .. }
        | Plan::Rot32 { .. }
        | Plan::BitTst { .. }
        | Plan::CcToReg { .. }
        | Plan::CcFromReg { .. }
        | Plan::CcNot
        | Plan::Load { .. }
        | Plan::Store { .. }
        | Plan::Push { .. }
        | Plan::Pop { .. }
        | Plan::PushMulti { .. }
        | Plan::PopMulti { .. }
        | Plan::Link { .. }
        | Plan::Unlink
        | Plan::Cache { .. }
        | Plan::Lsetup { .. }
        | Plan::BrCc { .. }
        | Plan::Jump { .. }
        | Plan::Call { .. }
        | Plan::Rts
        | Plan::SignBits { .. }
        | Plan::Cli { .. }
        | Plan::Sti { .. }
        | Plan::PushSys { r: SysReg::Reti }
        | Plan::PopSys { r: SysReg::Reti }
        | Plan::AccZero { .. }
        | Plan::AccMov { .. }
        | Plan::AccSet { .. }
        | Plan::AqFromCc { .. }
        | Plan::RdCycles { .. }
        | Plan::Rti
        | Plan::Raise { .. }
        | Plan::Idle => (0, 0),
        Plan::MinMax16V { .. }
        | Plan::Abs16V { .. }
        | Plan::ShiftBy { .. }
        | Plan::AShift16Imm { .. }
        | Plan::AShift16By { .. }
        | Plan::AShift16VImm { .. } => (FN | FZ | FV, 0),
        Plan::AddSubVec16 { .. } | Plan::Neg16V { .. } | Plan::AddSub32Dual { .. } => (FALL, 0),
        Plan::Extract { .. } => (FALL, 0),
        // Through `p_mac`: the interpreter's `apply_mac` on `Regs`, ASTAT as a word.
        Plan::Mac { .. } | Plan::Mult32 { .. } if mac_callout(p) => (FALL, FALL),
        // The ASTAT word: pushing reads every flag; popping writes them all.
        Plan::PushSys { r: SysReg::Astat } => (0, FALL),
        Plan::PopSys { r: SysReg::Astat } => (FALL, 0),
        Plan::Alu32 { .. } | Plan::Not32 { .. } | Plan::Ext { .. } | Plan::BitMod { .. } => {
            (FALL, 0)
        }
        Plan::AddAc0 { .. } => (FALL, FC),
        Plan::Add16 { .. } => (FALL, 0),
        Plan::Neg32 { .. } | Plan::MinMax32 { .. } | Plan::Abs32 { .. } => (FN | FZ | FV, 0),
        Plan::ShiftImm { .. } | Plan::LShift16Imm { .. } => (FN | FZ | FV, 0),
        Plan::ShiftReg { kind, .. } if !matches!(kind, ShiftKind::Asl { .. }) => (FN | FZ | FV, 0),
        // Every `Dreg = Dreg * Dreg` mode is compiled (the 32 x 32 rows included).
        Plan::Mult32 { .. } => (FV, 0),
        // A 32 x 32 row sets V when it writes a register (the multiply, or W0); AV0 is in x8.
        Plan::Mac { word, kind: 3 } => (if row32_sets_v(word) { FV } else { 0 }, 0),
        // V only when a unit writes a register: the accumulator-only form leaves it alone.
        Plan::Mac { word, kind } if mac16_ok(word, kind) => {
            (if mac16_writes(word) { FV } else { 0 }, 0)
        }
        // AV0 and AV1 are in x8.
        Plan::AccShift { .. } => (FN | FZ, 0),
        Plan::AccAdd => (FN | FZ | FC, 0),
        Plan::Cmp { flags, .. } => (if flags { FN | FZ | FC } else { 0 }, 0),
        Plan::CcStat { bit, .. } => {
            let u = match u32::from(bit) {
                0 => FZ,
                1 => FN,
                2 | 12 => FC,
                3 | 24 => FV,
                _ => 0,
            };
            (0, u)
        }
        _ => return None,
    })
}

/// A MAC slot the emitter does not compile (the complex MAC, the 16-bit rows it does not take):
/// run through `p_mac` (the interpreter's `apply_mac`, as Cranelift's `h_mac`), alone only (in
/// a bundle the whole instruction is a call-out).
fn mac_callout(p: &Plan) -> bool {
    match *p {
        Plan::Mac { word, kind: 3 } => !row32_ok(word),
        Plan::Mac { word, kind } => !mac16_ok(word, kind),
        Plan::Mult32 { .. } => false,
        _ => false,
    }
}

/// A 32 x 32 row (`MacKind::Mult32`) the emitter compiles ([`E::row32`]): every one.
fn row32_ok(_w: u32) -> bool {
    true
}

/// Whether a 32 x 32 row writes V (`apply_mac`: the plain multiply always, the accumulating
/// row with W0).
fn row32_sets_v(w: u32) -> bool {
    (w >> 20) & 1 == 1 || (w >> 13) & 1 == 1
}

/// Whether a 16-bit row writes a data register (W1 or W0).
fn mac16_writes(w: u32) -> bool {
    (w >> 18) & 1 != 0 || (w >> 13) & 1 != 0
}

/// The 16-bit MAC forms taken, in the default mode with no (M) option: a dual-or-single MAC
/// (`Trad`) with 32-bit register results (P set), or one that writes no register at all (the
/// accumulator-only form, MMOD0's default row, which assemblers encode with P clear: with W0
/// and W1 clear, `apply_mac` reads neither P nor the destination field). The multiplies without an
/// accumulator also with results in halves (P clear, [`E::mult16_half`]).
fn mac16_ok(w: u32, kind: u8) -> bool {
    let mmod = (w >> 21) & 15;
    let mm = (w >> 20) & 1;
    let p = (w >> 19) & 1;
    let dst = (w >> 6) & 7;
    let base = mm == 0 && p == 1 && dst & 1 == 0;
    let acc_only = mm == 0 && !mac16_writes(w);
    match kind {
        // At least one unit accumulates: a pure accumulator move also sets AZ/AN.
        1 => (base || acc_only) && mmod == 0 && ((w >> 16) & 3 != 3 || (w >> 11) & 3 != 3),
        // Mult16: the default, FU and IS modes to words, the default and T modes to halves.
        2 if p == 0 => mm == 0 && mac16_writes(w) && matches!(mmod, 0 | 2),
        2 => base && matches!(mmod, 0 | 4 | 8),
        _ => false,
    }
}

/// A guest register id (its `Regs` word index) for the bundle scheduler's sets.
fn rid(o: u32) -> u64 {
    1u64 << (o / 4)
}

fn loc_off(l: Loc) -> Option<u32> {
    match l {
        Loc::Off(o) => Some(o),
        _ => None,
    }
}

/// The accumulator's `Regs` offset.
fn acc_off(n: u8) -> u32 {
    (if n == 0 {
        offset_of!(Regs, a0)
    } else {
        offset_of!(Regs, a1)
    }) as u32
}

fn loc_id(l: Loc) -> u64 {
    match l {
        Loc::Off(o) => rid(o),
        Loc::AccW(n) | Loc::AccX(n) => rid(acc_off(n)),
    }
}

fn opnd_reads(o: Opnd) -> Option<u64> {
    Some(match o {
        Opnd::Reg(l) | Opnd::Lo(l) | Opnd::Hi(l) | Opnd::Byte(l) => loc_id(l),
        Opnd::Imm(_) => 0,
    })
}

fn opnd_writes(o: Opnd) -> Option<u64> {
    Some(match o {
        Opnd::Reg(l) | Opnd::Lo(l) | Opnd::Hi(l) => loc_id(l),
        _ => return None,
    })
}

fn rgo(field: usize, k: usize) -> u32 {
    (field + 4 * k) as u32
}

/// The scheduler's parts of an instruction.
#[derive(Clone, Copy)]
enum Part {
    Op(Plan),
    /// Memory slot `k`: a load or store (its address computed in the probe phase).
    Mem(usize),
    /// The pointer update of memory slot `k`, or a DAG modify slot.
    Post(usize),
}

/// One memory slot of an instruction.
#[derive(Clone, Copy)]
struct MemSlot {
    load: bool,
    width: u32,
    signed: bool,
    /// Load destination or store source.
    val: Opnd,
    addr: AddrPlan,
    /// The address register once computed.
    areg: R,
    /// Pinned register the address is (no scratch), for the scheduler.
    areg_guest: Option<u32>,
}

struct E<'a> {
    a: Asm,
    b: &'a BlockIn<'a>,
    form: Form,
    thunk: u64,
    stubs: Stubs,
    /// Instruction `i` runs through the call-out.
    callout: Vec<bool>,
    /// The end of the current instruction (where a call-out that continues goes on).
    after: Label,
    live: Vec<u8>,
    i: usize,
    free: u8,
    /// Emitting the body of a specialised loop of unit `u` (its LC in [`LCREG`]).
    spec: Option<usize>,
    links: Vec<(Label, u32, Label)>,
    entry: Label,
    body: Label,
    /// Exit-before stubs by (instruction, spec): the stub, and its place with x1 (the
    /// call-out's instruction argument) set.
    exits: Vec<Option<(Label, Label)>>,
    /// The same for the specialised loop of each unit.
    exits_spec: [Vec<Option<(Label, Label)>>; 2],
    /// Whether the current instruction's sequence left host C as the guest's.
    fail: bool,
    /// The instruction whose emission failed (it becomes a call-out).
    failed: Option<usize>,
    /// A data estimate charged the miss price without the recent-line table (no scratch
    /// register free, `line_probe`): this block's estimates are not the table's.
    est_fixed: bool,
}

/// Emit block `b` in `form` for placement at `base`, with the shared stubs at `stubs`.
pub fn emit(b: &BlockIn, form: Form, base: u64, stubs: Stubs) -> Option<Out> {
    let r = emit_inner(b, form, base, stubs);
    if r.is_none() && form == Form::Fast && std::env::var_os("EMU_XY_PIN_WHY").is_some() {
        let why = why(b);
        eprintln!("pin-refused {:#010x} len {}: {why}", b.start, b.insns.len());
    }
    r
}

/// The first reason a block is not covered (diagnostics, `EMU_XY_PIN_WHY`).
fn why(b: &BlockIn) -> String {
    let n = b.insns.len();
    format!(
        "emitter (last plan {:?}, bottom {}, event {})",
        b.plans[n - 1],
        b.bottom,
        b.insns[n - 1].event
    )
}

/// Whether plan `p` is a control transfer the block's end emits.
fn is_branch(p: &Plan) -> bool {
    matches!(
        p,
        Plan::BrCc { .. } | Plan::Jump { .. } | Plan::Call { .. } | Plan::Rts
    )
}

fn emit_inner(b: &BlockIn, form: Form, base: u64, stubs: Stubs) -> Option<Out> {
    let n = b.insns.len();
    for (i, d) in b.insns.iter().enumerate() {
        if d.event && i + 1 != n {
            return None;
        }
        // A control transfer the end emits ends the block.
        if i + 1 != n && !d.slow && is_branch(&b.plans[i]) {
            return None;
        }
    }
    // Which instructions run through the call-out: slow ones, plans the emitter does not
    // take, odd static targets, and those whose emission fails (found by emitting: the block
    // is emitted again with that one a call-out, since the flags live before it change).
    let mut callout: Vec<bool> = (0..n)
        .map(|i| {
            let d = &b.insns[i];
            let p = b.plans[i];
            // A static target that is odd raises its exception on the interpreter.
            let odd = matches!(
                p,
                Plan::BrCc { target, .. }
                    | Plan::Jump { target: Tgt::Static(target) }
                    | Plan::Call { target: Tgt::Static(target) } if target & 1 != 0
            );
            // RTI, RAISE and IDLE end their block (event-sensitive); the flat mode completes
            // IDLE as a no-op, and a loop bottom keeps them on the interpreter.
            let sys = match p {
                Plan::Rti | Plan::Idle => b.flat || b.bottom || i + 1 != n || d.par.is_some(),
                Plan::Raise { .. } => i + 1 != n || d.par.is_some(),
                _ => false,
            };
            let test = stubs.callouts_only && !end_emits(&p);
            d.slow || odd || sys || test || flags_of(&p).is_none()
        })
        .collect();
    loop {
        let mut defs = vec![0u8; n];
        let mut uses = vec![0u8; n];
        let mut exits = vec![false; n];
        for i in 0..n {
            let d = &b.insns[i];
            let p = b.plans[i];
            if callout[i] {
                // The interpreter reads and writes ASTAT as a word.
                defs[i] = FALL;
                uses[i] = FALL;
                exits[i] = true;
            } else {
                let (df, us) = flags_of(&p).expect("checked");
                defs[i] = df;
                uses[i] = us;
                exits[i] = can_exit(d, &p) || form == Form::Precise;
            }
        }
        // Live flags after each instruction: all at the end and before any instruction that
        // can leave the block.
        let mut live = vec![0u8; n];
        let mut cur = FALL;
        for i in (0..n).rev() {
            live[i] = cur;
            cur = (cur & !defs[i]) | uses[i];
            if exits[i] {
                cur = FALL;
            }
        }
        let mut a = Asm::new();
        let entry = a.label();
        let body = a.label();
        let after = a.label();
        let mut e = E {
            a,
            b,
            form,
            thunk: stubs.thunk,
            stubs,
            callout: callout.clone(),
            after,
            live,
            i: 0,
            free: FREE_ALL,
            spec: None,
            links: Vec::new(),
            entry,
            body,
            exits: vec![None; n],
            exits_spec: [vec![None; n], vec![None; n]],
            fail: false,
            failed: None,
            est_fixed: false,
        };
        if e.block().is_none() {
            match e.failed {
                Some(i) if !callout[i] => {
                    if std::env::var_os("EMU_XY_PIN_WHY").is_some() {
                        eprintln!(
                            "pin-why insn {:#010x} {:?} par {:?}",
                            b.insns[i].pc, b.plans[i], b.insns[i].par
                        );
                    }
                    callout[i] = true;
                    continue;
                }
                _ => {
                    if std::env::var_os("EMU_XY_PIN_WHY").is_some() {
                        eprintln!(
                            "pin-why block() failed at insn {} {:?} par {:?}",
                            e.i, b.plans[e.i], b.insns[e.i].par
                        );
                    }
                    return None;
                }
            }
        }
        if e.fail {
            return None;
        }
        return finish(e, base);
    }
}

fn finish(mut e: E, base: u64) -> Option<Out> {
    let hot = e.a.hot_len();
    let counts = e.a.counts;
    let spec = counts[1].iter().sum::<usize>() > 0;
    let links: Vec<(Label, u32, Label)> = std::mem::take(&mut e.links);
    let Some((words, labels)) = e.a.finish_at(base) else {
        if std::env::var_os("EMU_XY_PIN_WHY").is_some() {
            eprintln!("pin-why finish failed");
        }
        return None;
    };
    let links = links
        .iter()
        .map(|&(s, pc, st)| Some((labels[s.0]?, pc, labels[st.0]?)))
        .collect::<Option<Vec<_>>>()?;
    let callouts = e.callout.iter().filter(|&&c| c).count();
    Some(Out {
        counts,
        spec,
        words,
        hot,
        links,
        callouts,
        est_fixed: e.est_fixed,
    })
}

/// Whether instruction `d` (slot-0 plan `p`) may leave the block before it completes: a memory
/// access (a map miss), an odd dynamic target.
fn can_exit(d: &Decoded, p: &Plan) -> bool {
    let mem = |q: &Plan| {
        matches!(
            q,
            Plan::Load { .. }
                | Plan::Store { .. }
                | Plan::Push { .. }
                | Plan::Pop { .. }
                | Plan::PushMulti { .. }
                | Plan::PopMulti { .. }
                | Plan::Link { .. }
                | Plan::Unlink
                | Plan::PushSys { .. }
                | Plan::PopSys { .. }
        )
    };
    mem(p)
        || mac_callout(p)
        || d.par.is_some_and(|par| par.iter().any(mem))
        || matches!(
            p,
            Plan::Jump {
                target: Tgt::Reg(_) | Tgt::PcPlusReg(_)
            } | Plan::Call {
                target: Tgt::Reg(_) | Tgt::PcPlusReg(_)
            } | Plan::Rti
        )
}

/// A last instruction whose code `end` emits (it leaves, or transfers control).
fn end_emits(p: &Plan) -> bool {
    is_branch(p) || matches!(p, Plan::Rti | Plan::Idle)
}

impl E<'_> {
    fn len(&self) -> usize {
        self.b.insns.len()
    }

    /// What the first `done` instructions take from the budget: `done`, or with the timed
    /// translator's costs their cycles in units of `timed::UNIT` plus `done` (`timed.rs`).
    fn units(&self, done: usize) -> i64 {
        match self.b.charge {
            Some(t) => {
                let entry = if done > 0 { t.entry_ticks as i64 } else { 0 };
                UNIT * t.upto(done) as i64 + TICK * entry + done as i64
            }
            None => done as i64,
        }
    }

    /// `x7 += k`, for any `k` (a timed block's charge may not fit `add_k`'s 24 bits: then
    /// through T1, which no budget adjustment's neighbours hold).
    fn bud_add(&mut self, k: i64) {
        self.add_any(BUD, BUD, k, T1);
    }

    /// `rd = rn + k` (64-bit) for any `k`, through `tmp` when `k` needs more than 24 bits.
    fn add_any(&mut self, rd: R, rn: R, k: i64, tmp: R) {
        if k.unsigned_abs() < 1 << 24 {
            self.a.add_k(true, rd, rn, k);
        } else {
            self.a.mov_imm_x(tmp, k.unsigned_abs());
            if k < 0 {
                self.a.sub(true, rd, rn, tmp);
            } else {
                self.a.add(true, rd, rn, tmp);
            }
        }
    }

    /// The timed translator's exit cost of the last instruction leaving taken or not
    /// (`Timeline::exit`), off x7 before the stop check: BPEN (`Ctx::bp`) picks between the
    /// two prices when they differ. Clobbers T0, T1; no flags.
    fn exit_charge(&mut self, taken: bool) {
        let Some(t) = self.b.charge else {
            return;
        };
        let (x_off, x_on) = (t.exit(false, taken) as i64, t.exit(true, taken) as i64);
        let old = self.a.set_tag(cat::ACCOUNT);
        self.bud_add(-UNIT * x_off);
        if x_on != x_off {
            let skip = self.a.label();
            self.a.mem_imm(Mem::LdrX, T0, SP, Frame::CTX);
            self.a.mem_imm(Mem::LdrX, T0, T0, off(offset_of!(Ctx, bp)));
            self.a.cb(false, true, T0, skip);
            // A taken exit through a branch the BP table does not hold costs as with BPEN
            // clear (the fetch check's BP word, `timed::FetchCheck`).
            if let (true, Some(f)) = (taken, self.b.fetch) {
                if let Some(o) = crate::translate::timed::bp_miss_offset(&f.sets) {
                    self.a.mov_imm_x(T0, f.seen.as_ptr() as u64 + o as u64);
                    self.a.mem_imm(Mem::LdrX, T0, T0, 0);
                    self.a.cb(true, true, T0, skip);
                }
            }
            self.bud_add(-UNIT * (x_on - x_off));
            self.a.bind(skip);
        }
        self.a.set_tag(old);
    }

    fn la(&self) -> u8 {
        self.live[self.i]
    }

    fn alloc(&mut self) -> Option<R> {
        let mask = if self.spec.is_some() {
            FREE_SPEC
        } else {
            FREE_ALL
        };
        let k = (0..POOL.len()).find(|&k| self.free & mask & (1 << k) != 0)?;
        self.free &= !(1 << k);
        Some(POOL[k])
    }

    fn release_all(&mut self) {
        self.free = FREE_ALL;
    }

    // ---- small sequences -------------------------------------------------------------------

    fn mov_k(&mut self, r: R, v: u32) {
        self.a.mov_imm_w(r, v);
    }

    /// Leave through the thunk at `pc` with `code` (cold or hot, as the caller is).
    fn leave(&mut self, pc: u32, code: i64) {
        self.mov_k(0, pc);
        self.a.mov_imm_x(1, code as u64);
        self.a.b_abs(self.thunk);
    }

    /// The pc already in w0.
    fn leave_w0(&mut self, code: i64) {
        self.a.mov_imm_x(1, code as u64);
        self.a.b_abs(self.thunk);
    }

    /// A pure helper on `Regs` through the call-out thunk (`p_mac`): the pinned
    /// state and every flag to `Regs` before, all of it back after. Clobbers the scratch
    /// registers.
    fn mac_call(&mut self, f: u64, a0: u64, a1: u64) {
        self.store_lc_if_spec();
        self.a.mov_imm_x(0, a0);
        self.a.mov_imm_x(1, a1);
        self.a.mov_imm_x(T0, f);
        self.a.bl_abs(self.stubs.callout);
        if let Some(u) = self.spec {
            self.a
                .mem_imm(Mem::LdrW, LCREG, REGS, rgo(offset_of!(Regs, lc), u));
        }
    }

    /// `h_sys` for the current instruction ([`super::p_sys`], through the leaf thunk; it reads
    /// none of the pinned state), with `ctx.budget` the budget before the instruction.
    /// Clobbers the scratch registers.
    /// The timed translator's fetch check at the block's entry (`timed::FetchCheck`;
    /// Cranelift's `emit::Emitter::fetch_check`): when a set the block's lines map to has
    /// changed since the block last fetched, `timed::h_fetch` prices the fetch through the leaf
    /// thunk, with `ctx.budget` the budget before the block, and x7 follows it. Clobbers the
    /// scratch registers; no flags.
    fn fetch_check(&mut self) {
        let Some(f) = self.b.fetch else {
            return;
        };
        let old = self.a.set_tag(cat::ACCOUNT);
        let cold = self.a.label();
        let back = self.a.label();
        self.a.mem_imm(Mem::LdrX, T0, SP, Frame::CTX);
        self.a
            .mem_imm(Mem::LdrX, T0, T0, off(offset_of!(Ctx, icgen)));
        self.a.mov_imm_x(2, f.seen.as_ptr() as u64);
        for k in 0..f.sets.len() {
            // The line's slot as last seen, then that slot's count against the one seen.
            self.a.mem_imm(Mem::LdrX, 3, 2, 16 * k as u32);
            self.a.addsub_sh(true, false, false, 3, T0, 3, Sh::Lsl, 3);
            self.a.mem_imm(Mem::LdrX, 3, 3, 0);
            self.a.mem_imm(Mem::LdrX, 4, 2, 16 * k as u32 + 8);
            self.a.eor(true, 3, 3, 4);
            self.a.cb(true, true, 3, cold);
        }
        self.a.bind(back);
        let was = self.a.cold(true);
        self.a.bind(cold);
        self.a.mem_imm(Mem::LdrX, T1, SP, Frame::BADJ);
        self.a.add(true, T1, BUD, T1);
        self.a.mem_imm(Mem::LdrX, T0, SP, Frame::CTX);
        self.a
            .mem_imm(Mem::StrX, T1, T0, off(offset_of!(Ctx, budget)));
        self.a.mov_imm_x(0, u64::from(self.b.id));
        self.a.mov_imm_x(1, 0);
        self.a
            .mov_imm_x(T0, crate::translate::timed::h_fetch as *const () as u64);
        self.a.bl_abs(self.stubs.leaf);
        self.a.mem_imm(Mem::LdrX, T0, SP, Frame::CTX);
        self.a
            .mem_imm(Mem::LdrX, BUD, T0, off(offset_of!(Ctx, budget)));
        self.a.mem_imm(Mem::LdrX, T1, SP, Frame::BADJ);
        self.a.sub(true, BUD, BUD, T1);
        self.a.b(back);
        self.a.cold(was);
        self.a.set_tag(old);
    }

    fn sys_call(&mut self, op: u32, n: u32) {
        let before = self.refund(self.i, true);
        self.a.mem_imm(Mem::LdrX, T1, SP, Frame::BADJ);
        self.a.add(true, T1, BUD, T1);
        self.add_any(T1, T1, before, T0);
        self.a.mem_imm(Mem::LdrX, T0, SP, Frame::CTX);
        self.a
            .mem_imm(Mem::StrX, T1, T0, off(offset_of!(Ctx, budget)));
        self.a.mov_imm_x(0, u64::from(op));
        self.a.mov_imm_x(1, u64::from(n));
        self.a.mov_imm_x(T0, self.stubs.p_sys);
        self.a.bl_abs(self.stubs.leaf);
    }

    fn store_lc_if_spec(&mut self) {
        if let Some(u) = self.spec {
            self.a
                .mem_imm(Mem::StrW, LCREG, REGS, rgo(offset_of!(Regs, lc), u));
        }
    }

    /// The cold stub for instruction `i` when one of its accesses misses the map or its
    /// dynamic target is odd (nothing of it done yet): the whole instruction through the
    /// call-out, then on after it.
    fn exit_before(&mut self, i: usize) -> Label {
        self.exit_stub(i).0
    }

    fn exit_stub(&mut self, i: usize) -> (Label, Label) {
        let spec = self.spec;
        let slot = match spec {
            Some(u) => &self.exits_spec[u][i],
            None => &self.exits[i],
        };
        if let Some(l) = *slot {
            return l;
        }
        let l = self.a.label();
        let was = self.a.cold(true);
        self.a.bind(l);
        let set = self.callout_seq(i, true);
        let after = self.after;
        self.a.b(after);
        self.a.cold(was);
        match spec {
            Some(u) => self.exits_spec[u][i] = Some((l, set)),
            None => self.exits[i] = Some((l, set)),
        }
        (l, set)
    }

    /// [`Self::exit_before`] once the first `priced` accesses of instruction `i` have passed their
    /// probes. The timed translator's probe charges the access as it passes, and the
    /// call-out runs the instruction from its start: the interpreter is told to charge nothing
    /// for those ([`PI_PRICED`]). A stub of its own at each call, on to [`Self::exit_before`]'s.
    fn exit_priced(&mut self, i: usize, priced: u64) -> Label {
        if priced == 0 || self.b.charge.is_none() {
            return self.exit_before(i);
        }
        let (_, set) = self.exit_stub(i);
        let l = self.a.label();
        let was = self.a.cold(true);
        self.a.bind(l);
        self.a
            .mov_imm_x(1, i as u64 | PI_MISS | priced << PI_PRICED);
        self.a.b(set);
        self.a.cold(was);
        l
    }

    /// The cold path of a lone plain load or store (not the block's last instruction) whose
    /// probe missed (an MMR, a page the map has not certified, a store into code): the access
    /// through `h_load`/`h_store` ([`super::p_mem`], through the leaf thunk: the helpers reach
    /// no pinned state, so it stays in the host registers), then the rest of the instruction
    /// here (the loaded value to its destination, the pointer update) and on after it; or
    /// leave as `p_insn`'s decision would: before it on an exception, after it with
    /// `EXIT_EVENT` when the access asks for an exit. Nothing of the instruction is done when
    /// the probe branches here. `None`: not such an access (the call-out runs it).
    fn lean_miss(&mut self, m: &MemSlot) -> Option<Label> {
        let i = self.i;
        let d = self.b.insns[i];
        if i + 1 == self.len() || d.par.is_some() || !matches!(m.width, 1 | 2 | 4) {
            return None;
        }
        // The value and pointer forms the hot path writes with `wr` and `post`.
        let ptr = match m.addr {
            AddrPlan::Plain(_) | AddrPlan::Offset(..) | AddrPlan::FpMinus(_) => None,
            AddrPlan::Post(l, p) => Some((l, p)),
            _ => return None,
        };
        let dst_off = match m.val {
            Opnd::Reg(Loc::Off(o)) | Opnd::Lo(Loc::Off(o)) | Opnd::Hi(Loc::Off(o)) => Some(o),
            _ => None,
        };
        if m.load && (dst_off.is_none() || ptr.is_some_and(|(l, _)| loc_off(l) == dst_off)) {
            return None;
        }
        if !m.load && matches!(m.val, Opnd::Reg(Loc::AccW(_) | Loc::AccX(_))) {
            return None;
        }
        let len = d.next.wrapping_sub(d.pc);
        if len > 15
            || !matches!(
                m.val,
                Opnd::Reg(Loc::Off(_))
                    | Opnd::Lo(Loc::Off(_))
                    | Opnd::Hi(Loc::Off(_))
                    | Opnd::Byte(Loc::Off(_))
                    | Opnd::Imm(_)
            )
        {
            return None;
        }
        let saved = (self.free, self.a.set_tag(cat::PROBE));
        let l = self.a.label();
        let was = self.a.cold(true);
        self.a.bind(l);
        self.store_lc_if_spec();
        // `ctx.budget`: the budget before the instruction.
        let before = self.refund(i, true);
        self.a.mem_imm(Mem::LdrX, T1, SP, Frame::BADJ);
        self.a.add(true, T1, BUD, T1);
        self.add_any(T1, T1, before, T0);
        self.a.mem_imm(Mem::LdrX, T0, SP, Frame::CTX);
        self.a
            .mem_imm(Mem::StrX, T1, T0, off(offset_of!(Ctx, budget)));
        self.a.mov_x(T1, m.areg);
        if !m.load {
            let v = self.rd(m.val, 2)?;
            if v != 2 {
                self.a.mov_w(2, v);
            }
        }
        self.a.mov_x(0, T1);
        let own = (self.units(i + 1) - self.units(i)) as u64 / UNIT as u64;
        let desc = u64::from(d.pc)
            | u64::from(m.width) << 32
            | u64::from(!m.load) << 35
            | u64::from(len) << 36
            | own.min(0xffff) << 40;
        self.a.mov_imm_x(1, desc);
        // The sixteenths in the instruction's cost, past its whole cycles (in `desc`).
        let ticks = match self.b.charge {
            Some(t) if i == 0 => t.entry_ticks % 16,
            _ => 0,
        };
        self.a
            .mov_imm_x(4, u64::from(self.b.id) << 8 | i as u64 | ticks << 40);
        self.a.mov_imm_x(T0, self.stubs.p_mem);
        self.a.bl_abs(self.stubs.leaf);
        // A store may have changed the map (a CPLB register): its pointer from the context.
        self.a.mem_imm(Mem::LdrX, T0, SP, Frame::CTX);
        self.a
            .mem_imm(Mem::LdrX, MAP, T0, off(offset_of!(Ctx, pin_map)));
        // The timed translator's access cost came off `ctx.budget` (`drain_timed`): x7 from it.
        if self.b.charge.is_some() {
            self.a
                .mem_imm(Mem::LdrX, BUD, T0, off(offset_of!(Ctx, budget)));
            self.a.mem_imm(Mem::LdrX, T1, SP, Frame::BADJ);
            self.a.sub(true, BUD, BUD, T1);
            self.add_any(BUD, BUD, -before, T1);
        }
        if let Some(u) = self.spec {
            self.a
                .mem_imm(Mem::LdrW, LCREG, REGS, rgo(offset_of!(Regs, lc), u));
        }
        let leave = self.a.label();
        self.a.tb(true, 0, 63, leave);
        self.lean_rest(m, ptr)?;
        let after = self.after;
        self.a.b(after);
        self.a.bind(leave);
        if self.b.charge.is_some() {
            // The access ended the turn, and the next one of the run has begun
            // (`turn_after_mmr`): on at the next instruction as a block's start.
            let ended = self.a.label();
            self.a.tb(false, 0, 61, ended);
            self.lean_rest(m, ptr)?;
            let a = self.refund(i, false);
            self.bud_add(a);
            self.go_static(d.next);
            self.a.set_tag(cat::PROBE);
            self.a.bind(ended);
        }
        let exc = self.a.label();
        self.a.tb(false, 0, 62, exc);
        // After the instruction: complete it, then the event exit at the next instruction (the
        // helper stored `ctx.stop`).
        self.lean_rest(m, ptr)?;
        let a = self.refund(i, false);
        self.bud_add(a);
        self.leave(d.next, EXIT_EVENT);
        // Before it: the exception exit at its pc.
        self.a.bind(exc);
        self.bud_add(before);
        self.leave(d.pc, crate::translate::ctx::EXIT_EXC);
        self.a.cold(was);
        self.free = saved.0;
        self.a.set_tag(saved.1);
        Some(l)
    }

    /// [`Self::lean_miss`]'s rest of the instruction after the access: a load's value (raw in
    /// w0) extended to its width into the destination, then the pointer update.
    fn lean_rest(&mut self, m: &MemSlot, ptr: Option<(Loc, Post)>) -> Option<()> {
        let free = self.free;
        if m.load {
            let t = match m.val {
                Opnd::Reg(Loc::Off(o)) => pinned(o).unwrap_or(T0),
                _ => T0,
            };
            match (m.width, m.signed) {
                (1, false) => self.a.ubfx(false, t, 0, 0, 8),
                (1, true) => self.a.sbfx(false, t, 0, 0, 8),
                (2, false) => self.a.ubfx(false, t, 0, 0, 16),
                (2, true) => self.a.sbfx(false, t, 0, 0, 16),
                _ => self.a.mov_w(t, 0),
            }
            self.wr(m.val, t)?;
        }
        if let Some((l, p)) = ptr {
            self.post(l, p, false)?;
        }
        self.free = free;
        Some(())
    }

    /// The budget refund that makes x7 the budget before instruction `i` (`before`) or after
    /// it, for an exit or a call-out there.
    fn refund(&self, i: usize, before: bool) -> i64 {
        let n = self.len();
        match (self.form, before) {
            (Form::Fast, true) => self.units(n) - self.units(i),
            (Form::Fast, false) => self.units(n) - self.units(i + 1),
            (Form::Precise, true) => self.units(i + 1) - self.units(i),
            (Form::Precise, false) => 0,
        }
    }

    /// Instruction `i` through the call-out ([`super::p_insn`]), every flag in NZCV before
    /// it: the pinned state to `Regs`, the instruction on the interpreter, the state back;
    /// when it asks to leave, a cold stub leaves through the memory-state thunk with the
    /// budget before or after the instruction. Clobbers the scratch registers.
    /// Returns its place with x1, the instruction argument, set (for [`Self::exit_priced`]).
    fn callout_seq(&mut self, i: usize, miss: bool) -> Label {
        let old = self.a.set_tag(cat::CONTROL);
        let arg = i as u64 | if miss { PI_MISS } else { 0 };
        self.a.mov_imm_x(1, arg);
        let set = self.a.label();
        self.a.bind(set);
        self.store_lc_if_spec();
        let before = self.refund(i, true);
        self.bud_add(before);
        self.a.mov_imm_x(0, u64::from(self.b.id));
        self.a.mov_imm_x(T0, self.stubs.p_insn);
        self.a.bl_abs(self.stubs.callout);
        self.bud_add(-before);
        if let Some(u) = self.spec {
            self.a
                .mem_imm(Mem::LdrW, LCREG, REGS, rgo(offset_of!(Regs, lc), u));
        }
        let leave = self.a.label();
        let cont = self.a.label();
        let in_cold = self.a.cold(true);
        // From a cold stub the leaving path is laid inline, past the continuation.
        self.a.cold(in_cold);
        if in_cold {
            self.a.cb(false, true, 0, cont);
        } else {
            self.a.cb(true, true, 0, leave);
        }
        let was = self.a.cold(true);
        self.a.bind(leave);
        let after = self.a.label();
        let go = self.a.label();
        self.a.tb(true, 0, 8, after);
        self.bud_add(before);
        self.a.b(go);
        self.a.bind(after);
        let a = self.refund(i, false);
        self.bud_add(a);
        self.a.bind(go);
        self.a.logic_imm(true, 0, 1, 0, 0xff);
        self.a.b_abs(self.stubs.thunk_mem);
        self.a.cold(was);
        if in_cold {
            self.a.bind(cont);
        }
        self.a.set_tag(old);
        set
    }

    /// Set VS in x8.
    fn set_vs(&mut self) {
        self.a.logic_imm(true, 1, AST, AST, 1 << B_VS);
    }

    /// Cold: NZCV := (N, Z of `r` per `nz`, C kept or from `c`, V := `v`). `nz`: 32 the word,
    /// 16 its low half shifted up by the caller, 0 leave N and Z.
    fn cold_nzcv(&mut self, r: Option<R>, keep_c: bool, c_from: Option<R>, v: bool) {
        self.a.mrs_nzcv(T0);
        let mut keep = 0u64;
        if keep_c && c_from.is_none() {
            keep |= N_C;
        }
        if r.is_none() {
            keep |= N_N | N_Z;
        }
        if keep == 0 {
            self.a.mov_x(T0, ZR);
        } else if keep != (N_N | N_Z | N_C | N_V) {
            self.a.logic_imm(true, 0, T0, T0, keep);
        }
        if let Some(r) = r {
            self.a.lsr_imm(false, T1, r, 31);
            self.a.bfi(true, T0, T1, 31, 1);
            self.a.clz(false, T1, r);
            self.a.lsr_imm(false, T1, T1, 5);
            self.a.bfi(true, T0, T1, 30, 1);
        }
        if let Some(c) = c_from {
            self.a.bfi(true, T0, c, 29, 1);
        }
        if v {
            self.a.logic_imm(true, 1, T0, T0, N_V);
        }
        self.a.msr_nzcv(T0);
    }

    /// N and Z of `r`, V cleared, C kept (from `c_saved` when the sequence before clobbered
    /// it), for the live flags `la`.
    fn nz_v0(&mut self, r: R, la: u8, c_saved: Option<R>) {
        let old = self.a.set_tag(cat::FLAGS);
        self.nz_v0_inner(r, la, c_saved);
        self.a.set_tag(old);
    }

    fn nz_v0_inner(&mut self, r: R, la: u8, c_saved: Option<R>) {
        if la & (FN | FZ | FV) == 0 && (la & FC == 0 || c_saved.is_none()) {
            return;
        }
        if la & FC != 0 {
            if let Some(s) = c_saved {
                self.a.subs_imm(false, ZR, s, 1);
            }
            let done = self.a.label();
            self.a.ccmp_imm(false, r, 0, 0, Cond::Cs);
            self.a.bcond(Cond::Cs, done);
            self.a.tst(false, r, r);
            self.a.bind(done);
        } else {
            self.a.tst(false, r, r);
        }
    }

    /// The flags of the halves of `r`: AZ either 0, AN either negative, V := `v`; AC0 kept, or with
    /// `c_low` whether the low half is 0. Uses T0 and T1.
    fn nz_halves(&mut self, r: R, v: bool, c_low: bool) {
        let old = self.a.set_tag(cat::FLAGS);
        self.a.lsr_imm(false, T0, r, 16);
        self.a.clz(false, T0, T0);
        self.a.ubfx(false, T1, r, 0, 16);
        self.a.clz(false, T1, T1);
        self.a.orr(false, T0, T0, T1);
        self.a.lsr_imm(false, T0, T0, 5);
        self.a.logic_imm(false, 0, T1, r, 0x8000_8000);
        self.a.clz(false, T1, T1);
        self.a.lsr_imm(false, T1, T1, 5);
        self.a.logic_imm(false, 2, T1, T1, 1);
        self.a.bfi(false, T0, T1, 1, 1);
        // T0: Z in bit 0, N in bit 1.
        self.a.mrs_nzcv(T1);
        self.a.bfi(true, T1, T0, 30, 2);
        if c_low {
            self.a.ubfx(false, T0, r, 0, 16);
            self.a.clz(false, T0, T0);
            self.a.lsr_imm(false, T0, T0, 5);
            self.a.bfi(true, T1, T0, 29, 1);
        }
        if v {
            self.a.logic_imm(true, 1, T1, T1, N_V);
        } else {
            self.a.logic_imm(true, 0, T1, T1, !N_V);
        }
        self.a.msr_nzcv(T1);
        self.a.set_tag(old);
    }

    /// The flags of the results `p` and `m`: AZ either 0, AN either negative, AC0 `c`, V := `v`.
    /// Uses T0 and T1.
    fn nz_words(&mut self, p: R, m: R, c: R, v: bool) {
        let old = self.a.set_tag(cat::FLAGS);
        self.a.orr(false, T0, p, m);
        self.a.logic_imm(false, 0, T0, T0, N_N);
        for r in [p, m] {
            self.a.clz(false, T1, r);
            self.a.lsr_imm(false, T1, T1, 5);
            self.a.logic_sh(false, 1, false, T0, T0, T1, Sh::Lsl, 30);
        }
        self.a.bfi(false, T0, c, 29, 1);
        if v {
            self.a.logic_imm(false, 1, T0, T0, N_V);
        }
        self.a.msr_nzcv(T0);
        self.a.set_tag(old);
    }

    /// V := 0 with N, Z, C kept (the hot path of an operation that defines V only).
    fn v0_keep(&mut self, la: u8) {
        let old = self.a.set_tag(cat::FLAGS);
        self.v0_keep_inner(la);
        self.a.set_tag(old);
    }

    fn v0_keep_inner(&mut self, la: u8) {
        if la & FV == 0 {
            return;
        }
        let cold = self.a.label();
        let back = self.a.label();
        self.a.bcond(Cond::Vs, cold);
        self.a.bind(back);
        let was = self.a.cold(true);
        self.a.bind(cold);
        self.a.mrs_nzcv(T0);
        self.a.logic_imm(true, 0, T0, T0, !N_V);
        self.a.msr_nzcv(T0);
        self.a.b(back);
        self.a.cold(was);
    }

    // ---- operands -----------------------------------------------------------------------------

    /// The register holding `o`'s value: a pinned register itself, else loaded or computed into
    /// `t` (halves and bytes zero-extended, as `emit::rd`).
    fn rd(&mut self, o: Opnd, t: R) -> Option<R> {
        let needs = match o {
            Opnd::Reg(Loc::Off(off)) => pinned(off).is_none(),
            _ => true,
        };
        let t = if t == LAZY && needs { self.alloc()? } else { t };
        Some(match o {
            Opnd::Imm(v) => {
                self.mov_k(t, v);
                t
            }
            Opnd::Reg(Loc::AccW(n)) => {
                self.a.mem_imm(Mem::LdrW, t, REGS, acc_off(n));
                t
            }
            Opnd::Reg(Loc::AccX(n)) => {
                self.a.mem_imm(Mem::Ldrsb, t, REGS, acc_off(n) + 4);
                t
            }
            Opnd::Reg(l) => {
                let o = loc_off(l)?;
                match pinned(o) {
                    Some(h) => h,
                    None => {
                        self.a.mem_imm(Mem::LdrW, t, REGS, o);
                        t
                    }
                }
            }
            Opnd::Lo(l) | Opnd::Hi(l) | Opnd::Byte(l) => {
                let o2 = loc_off(l)?;
                let src = match pinned(o2) {
                    Some(h) => h,
                    None => {
                        self.a.mem_imm(Mem::LdrW, t, REGS, o2);
                        t
                    }
                };
                match o {
                    Opnd::Lo(_) => self.a.ubfx(false, t, src, 0, 16),
                    Opnd::Hi(_) => self.a.lsr_imm(false, t, src, 16),
                    _ => self.a.ubfx(false, t, src, 0, 8),
                }
                t
            }
        })
    }

    /// Where an operation should put a result for `o`: the pinned register when `o` is one
    /// whole, else `t` (then [`Self::wr`]).
    fn dst(&self, o: Opnd, t: R) -> R {
        if let Opnd::Reg(Loc::Off(off)) = o {
            if let Some(h) = pinned(off) {
                return h;
            }
        }
        t
    }

    /// Write `v` to `o` (a no-op when `v` is already `o`'s pinned register).
    fn wr(&mut self, o: Opnd, v: R) -> Option<()> {
        match o {
            Opnd::Reg(Loc::AccW(n)) => self.a.mem_imm(Mem::StrW, v, REGS, acc_off(n)),
            Opnd::Reg(Loc::AccX(n)) => self.a.mem_imm(Mem::Strb, v, REGS, acc_off(n) + 4),
            Opnd::Reg(l) => {
                let off = loc_off(l)?;
                match pinned(off) {
                    Some(h) => {
                        if h != v {
                            self.a.mov_w(h, v);
                        }
                    }
                    None => self.a.mem_imm(Mem::StrW, v, REGS, off),
                }
            }
            Opnd::Lo(l) | Opnd::Hi(l) => {
                let off = loc_off(l)?;
                let at = if matches!(o, Opnd::Lo(_)) { 0 } else { 16 };
                match pinned(off) {
                    Some(h) => self.a.bfi(false, h, v, at, 16),
                    None => {
                        self.a.mem_imm(Mem::LdrW, T1, REGS, off);
                        self.a.bfi(false, T1, v, at, 16);
                        self.a.mem_imm(Mem::StrW, T1, REGS, off);
                    }
                }
            }
            _ => return None,
        }
        Some(())
    }

    // ---- the block ------------------------------------------------------------------------------

    fn block(&mut self) -> Option<()> {
        let n = self.len();
        let last = &self.b.insns[n - 1];
        let spec = self.form == Form::Fast
            && self.b.bottom
            && !last.term
            && self.b.chain
            && spec_ok(self.b);
        let entry = self.entry;
        self.a.bind(entry);
        let generic = self.a.label();
        let mut spec_tops = [None, None];
        self.a.set_tag(cat::ENTRY);
        if self.form == Form::Fast {
            self.fetch_check();
        }
        if spec {
            // The guard: the unit this bottom is live for, its top this block, LC >= 1.
            let pc_last = last.pc;
            let start = self.b.start;
            let try0 = self.a.label();
            let lb = offset_of!(Regs, lb);
            let lt = offset_of!(Regs, lt);
            let lc = offset_of!(Regs, lc);
            for u in [1usize, 0] {
                let next = if u == 1 { try0 } else { generic };
                let top = self.a.label();
                spec_tops[u] = Some(top);
                self.a.mem_imm(Mem::LdrW, T0, REGS, rgo(lb, u));
                self.mov_k(T1, pc_last);
                self.a.sub(false, T0, T0, T1);
                self.a.cb(true, false, T0, next);
                self.a.mem_imm(Mem::LdrW, LCREG, REGS, rgo(lc, u));
                self.a.cb(false, false, LCREG, next);
                self.a.mem_imm(Mem::LdrW, T0, REGS, rgo(lt, u));
                self.mov_k(T1, start);
                self.a.sub(false, T0, T0, T1);
                self.a.cb(true, false, T0, generic);
                self.a.b(top);
                if u == 1 {
                    self.a.bind(try0);
                }
            }
        }
        self.a.bind(generic);
        // The generic form.
        let body = self.body;
        self.charge(body);
        self.a.bind(body);
        self.insns()?;
        self.end()?;
        // The specialised loops.
        if spec {
            for u in [1usize, 0] {
                let top = spec_tops[u].expect("made above");
                self.spec = Some(u);
                // Count unit 0's copy only (the two are the same code).
                self.a.section = if u == 0 { 1 } else { 0 };
                let saved = self.a.counts;
                self.a.bind(top);
                let out = self.a.label();
                if let (Some(h), false) = (held::Held::of(self.b), self.callout[0]) {
                    self.held(&h, out);
                }
                let sbody = self.a.label();
                self.charge_spec(sbody, u);
                self.a.bind(sbody);
                self.insns()?;
                let lc = rgo(offset_of!(Regs, lc), u);
                let stop = self.a.label();
                self.a.set_tag(cat::LOOP);
                self.a.sub_imm(false, LCREG, LCREG, 1);
                self.a.cb(false, false, LCREG, out);
                self.a.set_tag(cat::ACCOUNT);
                self.a.tb(true, BUD, 63, stop);
                self.a.set_tag(cat::LOOP);
                self.a.b(top);
                let was = self.a.cold(true);
                self.a.bind(stop);
                self.a.mem_imm(Mem::StrW, LCREG, REGS, lc);
                self.next_turn(entry);
                self.leave(self.b.start, EXIT_STOP);
                self.a.cold(was);
                self.a.bind(out);
                self.a.mem_imm(Mem::StrW, ZR, REGS, lc);
                self.spec = None;
                if u == 1 {
                    self.a.counts = saved;
                }
                self.a.section = 0;
                // Unit 1 done (its LC now 0): unit 0's logic, then the fall-through; unit 0
                // done: the fall-through.
                self.bottom_tail(if u == 1 { &[0] } else { &[] })?;
            }
        }
        Some(())
    }

    /// Where the running turn ends in timed code, before leaving for it (cold, the state as the
    /// exit has it): begin the next turn of the run ([`super::PinTier::turn_stub`]) and go on at
    /// `on`, if there is one. An untimed run has no turns to go on with.
    fn next_turn(&mut self, on: Label) {
        self.next_turn_at(self.stubs.turn, on);
    }

    fn next_turn_at(&mut self, stub: u64, on: Label) {
        if self.b.charge.is_some() {
            self.a.bl_abs(stub);
            self.a.cb(false, true, T0, on);
        }
    }

    /// The fast form's charge at the entry: x7 -= len; the hard fit in the cold path.
    fn charge(&mut self, body: Label) {
        if self.form == Form::Precise {
            return;
        }
        self.a.set_tag(cat::ACCOUNT);
        let n = self.units(self.len());
        self.bud_add(-n);
        let cold = self.a.label();
        self.a.tb(true, BUD, 63, cold);
        let was = self.a.cold(true);
        self.a.bind(cold);
        self.a.mem_imm(Mem::LdrX, T0, SP, Frame::OVER1);
        self.a.add(true, T0, BUD, T0);
        if self.b.charge.is_some() {
            // The timed translator: the block runs whole on any cycle of the hard budget left
            // before it (`timed.rs`).
            self.add_any(T0, T0, n - UNIT, T1);
        }
        self.a.tb(false, T0, 63, body);
        self.bud_add(n);
        let entry = self.entry;
        self.next_turn_at(self.stubs.turn_hard, entry);
        self.leave(self.b.start, EXIT_BUDGET);
        self.a.cold(was);
    }

    fn charge_spec(&mut self, body: Label, u: usize) {
        self.a.set_tag(cat::ACCOUNT);
        let n = self.units(self.len());
        self.bud_add(-n);
        let cold = self.a.label();
        self.a.tb(true, BUD, 63, cold);
        let was = self.a.cold(true);
        self.a.bind(cold);
        self.a.mem_imm(Mem::LdrX, T0, SP, Frame::OVER1);
        self.a.add(true, T0, BUD, T0);
        if self.b.charge.is_some() {
            // The timed translator: the block runs whole on any cycle of the hard budget left
            // before it (`timed.rs`).
            self.add_any(T0, T0, n - UNIT, T1);
        }
        self.a.tb(false, T0, 63, body);
        self.bud_add(n);
        self.a
            .mem_imm(Mem::StrW, LCREG, REGS, rgo(offset_of!(Regs, lc), u));
        let entry = self.entry;
        self.next_turn_at(self.stubs.turn_hard, entry);
        self.leave(self.b.start, EXIT_BUDGET);
        self.a.cold(was);
    }

    fn insns(&mut self) -> Option<()> {
        let n = self.len();
        for i in 0..n {
            self.i = i;
            self.release_all();
            if self.form == Form::Precise {
                // An instruction runs while any of the hard budget is left (with the timed
                // translator's costs: a cycle, so a tail always ends past it by less than the
                // instruction's cost, as the interpreter's model).
                self.a.set_tag(cat::ACCOUNT);
                let cold = self.a.label();
                if self.b.charge.is_some() {
                    self.a.add_k(true, T0, BUD, -UNIT);
                    self.a.tb(true, T0, 63, cold);
                } else {
                    self.a.cb(false, true, BUD, cold);
                }
                let was = self.a.cold(true);
                self.a.bind(cold);
                let code = EXIT_BUDGET;
                self.leave(self.b.insns[i].pc, code);
                self.a.cold(was);
                let k = self.units(i + 1) - self.units(i);
                self.bud_add(-k);
            }
            let p = self.b.plans[i];
            let last = i + 1 == n;
            self.after = self.a.label();
            if self.callout[i] {
                self.callout_seq(i, false);
                let after = self.after;
                self.a.bind(after);
                continue;
            }
            if last && end_emits(&p) {
                // Emitted by `end` (a call-out for it never goes on: it leaves).
                let after = self.after;
                self.a.bind(after);
                break;
            }
            if is_branch(&p) {
                return None;
            }
            self.a.set_tag(cat::OP);
            if self.insn(p).is_none() {
                self.failed = Some(i);
                return None;
            }
            let after = self.after;
            self.a.bind(after);
        }
        Some(())
    }

    // ---- block ends -------------------------------------------------------------------------

    /// A branch to the static successor `pc` (a patchable site in the fast form, an exit in
    /// the precise form). The stop check comes before.
    fn go_static(&mut self, pc: u32) {
        self.a.set_tag(cat::CONTROL);
        if self.form == Form::Precise || !self.b.chain {
            self.leave(pc, EXIT_OK);
            return;
        }
        if self.b.rom == Some(pc) {
            match (self.b.pure, self.b.plans.last()) {
                (Some(f), Some(Plan::Call { .. })) if !self.b.bottom => self.pure_call(pc, f),
                _ => self.rom_call(pc),
            }
            return;
        }
        if pc == self.b.start {
            let e = self.entry;
            self.a.b(e);
            return;
        }
        let site = self.a.label();
        let stub = self.a.label();
        self.a.bind(site);
        self.a.b(stub);
        let was = self.a.cold(true);
        self.a.bind(stub);
        self.leave(pc, EXIT_OK);
        self.a.cold(was);
        self.links.push((site, pc, stub));
    }

    /// A static successor the `Rom` slot holds (`BlockIn::rom`; the stop check done): its
    /// service in the run ([`super::p_rom`], through the call-out thunk), then on at the entry
    /// it gives, or leave as it says (`Regs` hold the state, the budget is the block's).
    fn rom_call(&mut self, pc: u32) {
        self.a.mov_imm_x(0, u64::from(pc));
        self.a.mov_imm_x(T0, self.stubs.p_rom);
        self.a.bl_abs(self.stubs.callout);
        let leave = self.a.label();
        self.a.cb(true, true, 0, leave);
        self.a.mem_imm(Mem::LdrX, T0, SP, Frame::CTX);
        self.a
            .mem_imm(Mem::LdrX, T0, T0, off(offset_of!(Ctx, pin_next)));
        self.a.br(T0);
        let was = self.a.cold(true);
        self.a.bind(leave);
        self.a.logic_imm(true, 0, 1, 0, 0xff);
        self.a.b_abs(self.stubs.thunk_mem);
        self.a.cold(was);
    }

    /// A `CALL` of a routine at `pc` that only computes (`BlockIn::pure`; the stop check done): from
    /// here, and on to the next block as after any call. What [`super::p_rom`] does besides the
    /// service would find nothing to do. No access of the core's can have come since its last look
    /// at the interrupt lines, at an event or a yield: each is looked at where the access is made.
    /// The routine makes none, and what else `Translator::serve_trap` asks holds for the entry
    /// (`Ctx::pure`; the pinned tier runs only with the `Debug` and `Step` slots empty).
    fn pure_call(&mut self, pc: u32, f: cpu_api::PureService) {
        const COUNT: usize = offset_of!(Ctx, pure);
        let other = self.a.label();
        self.a.mem_imm(Mem::LdrX, T0, SP, Frame::CTX);
        self.a.mem_imm(Mem::LdrX, T1, T0, off(COUNT));
        self.a.cb(false, true, T1, other);
        self.a.add_imm(true, T1, T1, 1);
        self.a.mem_imm(Mem::StrX, T1, T0, off(COUNT));
        for k in 0..2 {
            self.a.mov_w(k, RMAP[2 * k as usize]);
            self.a.bfi(true, k, RMAP[2 * k as usize + 1], 32, 32);
        }
        self.a.mov_imm_x(T0, f as *const () as u64);
        self.a.bl_abs(self.stubs.pure);
        for k in 0..2 {
            self.a.mov_w(RMAP[2 * k as usize], k);
            self.a.lsr_imm(true, RMAP[2 * k as usize + 1], k, 32);
        }
        self.go_static(self.b.insns[self.len() - 1].next);
        let was = self.a.cold(true);
        self.a.bind(other);
        self.rom_call(pc);
        self.a.cold(was);
    }

    /// The stop check of a stop point (soft budget used up: `EXIT_STOP` at `pc`, or at w0
    /// when `pc` is `None`).
    fn stop_check(&mut self, pc: Option<u32>) {
        let old = self.a.set_tag(cat::ACCOUNT);
        let cold = self.a.label();
        match self.form {
            Form::Fast => self.a.tb(true, BUD, 63, cold),
            Form::Precise => {
                self.a.mem_imm(Mem::LdrX, T0, SP, Frame::OVER1);
                self.a.sub(true, T0, BUD, T0);
                self.a.tb(true, T0, 63, cold);
            }
        }
        let on = self.a.label();
        self.a.bind(on);
        let was = self.a.cold(true);
        self.a.bind(cold);
        if self.form == Form::Fast {
            self.next_turn(on);
        }
        match pc {
            Some(p) => self.leave(p, EXIT_STOP),
            None => self.leave_w0(EXIT_STOP),
        }
        self.a.cold(was);
        self.a.set_tag(old);
    }

    /// A dynamic successor in w0 (stop check done): the table, else the dispatcher.
    fn go_dynamic(&mut self) {
        self.a.set_tag(cat::CONTROL);
        if self.form == Form::Precise || !self.b.table {
            self.leave_w0(EXIT_OK);
            return;
        }
        let miss = self.a.label();
        self.a.mem_imm(Mem::LdrX, T0, SP, Frame::TABLE);
        self.a.ubfx(true, T1, 0, 1, super::TABLE_BITS);
        self.a.addsub_sh(true, false, false, T0, T0, T1, Sh::Lsl, 4);
        self.a.mem_imm(Mem::LdrW, T1, T0, 0);
        self.a.sub(false, T1, T1, 0);
        self.a.cb(true, false, T1, miss);
        self.a.mem_imm(Mem::LdrX, T0, T0, 8);
        self.a.br(T0);
        let was = self.a.cold(true);
        self.a.bind(miss);
        self.leave_w0(EXIT_OK);
        self.a.cold(was);
    }

    fn end(&mut self) -> Option<()> {
        self.a.set_tag(cat::CONTROL);
        let n = self.len();
        let i = n - 1;
        self.i = i;
        let d = self.b.insns[i];
        let p = self.b.plans[i];
        self.release_all();
        if self.callout[i] {
            // The instruction ran and went on: it fell through (a call-out that branches, is
            // event-sensitive or leaves otherwise leaves from `p_insn`).
            if self.b.bottom {
                self.bottom_tail(&[1, 0])?;
            } else {
                if d.term {
                    self.stop_check(Some(d.next));
                }
                self.go_static(d.next);
            }
            return Some(());
        }
        match p {
            // `exec_slot`'s RTI (Cranelift's form): IPEND and the model line (`h_sys`), then the
            // branch to RETI, an event exit that is a stop point. An odd RETI: the whole
            // instruction on the interpreter, which raises.
            Plan::Rti => {
                self.a
                    .mem_imm(Mem::LdrW, 0, REGS, off(offset_of!(Regs, reti)));
                let ex = self.exit_before(i);
                self.a.tb(true, 0, 0, ex);
                self.sys_call(super::super::helpers::SYS_RTI, 0);
                self.exit_charge(true);
                self.a
                    .mem_imm(Mem::LdrW, 0, REGS, off(offset_of!(Regs, reti)));
                self.a.mem_imm(Mem::LdrX, T0, SP, Frame::CTX);
                self.a.mov_imm_x(T1, 1);
                self.a
                    .mem_imm(Mem::StrX, T1, T0, off(offset_of!(Ctx, stop)));
                self.leave_w0(EXIT_EVENT);
                return Some(());
            }
            // The slow path's IDLE exit: the instruction counted, the pc after it.
            Plan::Idle => {
                self.leave(d.next, crate::translate::ctx::EXIT_IDLE);
                return Some(());
            }
            _ => {}
        }
        if d.event
            && d.par.is_none()
            && matches!(
                p,
                Plan::Cli { .. }
                    | Plan::Sti { .. }
                    | Plan::PushSys { r: SysReg::Reti }
                    | Plan::PopSys { r: SysReg::Reti }
                    | Plan::Raise { .. }
            )
        {
            // Also the RETI push and pop (IPEND[4]; `emit::pending_only`).
            // CLI or STI alone (`end_block_inner`): what the dispatcher's visit would do
            // differently from a chained entry is take a pending event (IMASK changed, nothing
            // else did), so the block leaves only when one is pending.
            // In the flat-memory mode no event is taken: it goes on.
            if !self.b.flat {
                let leave = self.a.label();
                self.pending_event(leave);
                let was = self.a.cold(true);
                self.a.bind(leave);
                self.event_end(d, p)?;
                self.a.cold(was);
            }
            if self.b.bottom {
                self.bottom_tail(&[1, 0])?;
            } else {
                if d.term {
                    self.stop_check(Some(d.next));
                }
                self.go_static(d.next);
            }
            return Some(());
        }
        if d.event {
            return self.event_end(d, p);
        }
        self.end_plan(d, p)
    }

    /// Branch to `yes` when an event is pending, as `Cec::pending` decides it at the
    /// dispatcher (`emit::Emitter::pending_event`): the lowest set bit of
    /// `ILAT & (IMASK | ALWAYS_ENABLED) & 0xffff` is below the lowest active level of
    /// `IPEND & !DISABLE`, and is not an interrupt held by IPEND[4]. With self-nesting modelled
    /// it may also be that level: the dispatcher knows whether SYSCFG.SNEN is set. No host
    /// flags; clobbers w0-w2, T0, T1.
    fn pending_event(&mut self, yes: Label) {
        use crate::interp::cec::{ALWAYS_ENABLED, DISABLE, LEVEL_IVHW};
        let ld = |e: &mut Self, r: R, f: usize| e.a.mem_imm(Mem::LdrW, r, REGS, off(f));
        ld(self, 0, offset_of!(Regs, ilat));
        ld(self, 1, offset_of!(Regs, imask));
        ld(self, 2, offset_of!(Regs, ipend));
        let ok = self.a.logic_imm(false, 1, 1, 1, u64::from(ALWAYS_ENABLED));
        debug_assert!(ok);
        self.a.and(false, 0, 0, 1);
        self.a.logic_imm(false, 0, 0, 0, 0xffff);
        let no = self.a.label();
        if self.b.self_nest {
            self.a.cb(false, false, 0, no);
        }
        self.a.rbit(false, T0, 0);
        self.a.clz(false, T0, T0);
        // `!DISABLE & 0xffff` is no bitmask immediate.
        self.mov_k(1, !DISABLE & 0xffff);
        self.a.and(false, 1, 2, 1);
        self.a.rbit(false, T1, 1);
        self.a.clz(false, T1, T1);
        // level < active level (or not above it, self-nesting), else not pending.
        self.a.sub(false, T1, T0, T1);
        if self.b.self_nest {
            self.a.sub_imm(false, T1, T1, 1);
        }
        self.a.tb(false, T1, 31, no);
        // An interrupt (level >= IVHW) held by IPEND[4] is not pending.
        self.a.sub_imm(false, T1, T0, u32::from(LEVEL_IVHW));
        self.a.tb(true, T1, 31, yes);
        let ok = self.a.logic_imm(false, 0, T1, 2, u64::from(DISABLE));
        debug_assert!(ok);
        self.a.cb(false, false, T1, yes);
        self.a.bind(no);
    }

    /// The end of a block whose last instruction is event-sensitive (and compiled): leave
    /// for the dispatcher's checks after it.
    fn event_end(&mut self, d: Decoded, p: Plan) -> Option<()> {
        {
            if is_branch(&p) {
                return None;
            }
            // The dispatcher re-runs its checks after it (`EXIT_EVENT`), a stop point when a
            // terminator or, at a loop bottom, a taken loop-back (`end_block_inner`).
            if self.b.bottom {
                self.loop_value();
                let st = self.a.label();
                if d.term {
                    self.a.mov_imm_x(T1, 1);
                } else {
                    self.mov_k(T0, d.next);
                    self.a.sub(false, T1, 0, T0);
                    self.a.cb(false, false, T1, st);
                    self.a.mov_imm_x(T1, 1);
                }
                self.a.bind(st);
                self.a.mem_imm(Mem::LdrX, T0, SP, Frame::CTX);
                self.a
                    .mem_imm(Mem::StrX, T1, T0, off(offset_of!(Ctx, stop)));
                self.leave_w0(EXIT_EVENT);
                return Some(());
            }
            if d.term {
                self.a.mem_imm(Mem::LdrX, T0, SP, Frame::CTX);
                self.a.mov_imm_x(T1, 1);
                self.a
                    .mem_imm(Mem::StrX, T1, T0, off(offset_of!(Ctx, stop)));
            }
            self.leave(d.next, EXIT_EVENT);
            Some(())
        }
    }

    /// The end of a block whose last instruction is compiled and not event-sensitive.
    fn end_plan(&mut self, d: Decoded, p: Plan) -> Option<()> {
        match p {
            Plan::BrCc { target, when } if self.b.bottom => {
                if target & 1 != 0 {
                    return None;
                }
                // A taken branch performs no loop action; the fall-through takes the loop
                // logic, whose ends are stop points (a branch is a terminator).
                let fall = self.a.label();
                self.a.tb(!when, AST, B_CC, fall);
                self.exit_charge(true);
                self.stop_check(Some(target));
                self.go_static(target);
                self.a.bind(fall);
                self.exit_charge(false);
                self.bottom_tail(&[1, 0])?;
            }
            Plan::BrCc { target, when } => {
                if target & 1 != 0 {
                    return None;
                }
                // The arm's exit cost (`exit_charge`), then the stop check for both arms
                // (both are stop points).
                if self.b.charge.is_some() {
                    let t_arm = self.a.label();
                    let join = self.a.label();
                    self.a.tb(when, AST, B_CC, t_arm);
                    self.exit_charge(false);
                    self.a.b(join);
                    self.a.bind(t_arm);
                    self.exit_charge(true);
                    self.a.bind(join);
                }
                let cold = self.a.label();
                match self.form {
                    Form::Fast => self.a.tb(true, BUD, 63, cold),
                    Form::Precise => {
                        self.a.mem_imm(Mem::LdrX, T0, SP, Frame::OVER1);
                        self.a.sub(true, T0, BUD, T0);
                        self.a.tb(true, T0, 63, cold);
                    }
                }
                let on = self.a.label();
                self.a.bind(on);
                let was = self.a.cold(true);
                self.a.bind(cold);
                if self.form == Form::Fast {
                    self.next_turn(on);
                }
                let taken = self.a.label();
                self.a.tb(when, AST, B_CC, taken);
                self.leave(d.next, EXIT_STOP);
                self.a.bind(taken);
                self.leave(target, EXIT_STOP);
                self.a.cold(was);
                let fall = self.a.label();
                self.a.tb(!when, AST, B_CC, fall);
                self.go_static(target);
                self.a.bind(fall);
                self.go_static(d.next);
            }
            // The loop's registers are written (`lsetup`); the count says whether to skip it.
            Plan::Lsetup {
                unit,
                skip: Some(k),
                ..
            } => {
                let skip = self.a.label();
                self.a
                    .mem_imm(Mem::LdrW, T0, REGS, rgo(offset_of!(Regs, lc), unit));
                self.a.cb(false, false, T0, skip);
                if k.le {
                    self.a.tb(true, T0, 31, skip);
                }
                self.exit_charge(false);
                if self.b.bottom {
                    self.bottom_tail(&[1, 0])?;
                } else {
                    self.stop_check(Some(d.next));
                    self.go_static(d.next);
                }
                // A taken branch: no loop action at a bottom.
                self.a.bind(skip);
                self.exit_charge(true);
                self.stop_check(Some(k.to));
                self.go_static(k.to);
            }
            Plan::Jump { target } => self.jump(target, None)?,
            Plan::Call { target } => self.jump(target, Some(d.next))?,
            Plan::Rts => {
                self.a
                    .mem_imm(Mem::LdrW, 0, REGS, off(offset_of!(Regs, rets)));
                self.exit_charge(true);
                self.stop_check(None);
                self.go_dynamic();
            }
            _ if self.b.bottom => {
                self.bottom_tail(&[1, 0])?;
            }
            _ => {
                if d.term {
                    self.stop_check(Some(d.next));
                }
                self.go_static(d.next);
            }
        }
        Some(())
    }

    /// A dynamic target into w0.
    fn target_w0(&mut self, t: Tgt) -> Option<()> {
        let (Tgt::Reg(l) | Tgt::PcPlusReg(l)) = t else {
            return None;
        };
        let v = self.rd(Opnd::Reg(l), 0)?;
        if v != 0 {
            self.a.mov_w(0, v);
        }
        if matches!(t, Tgt::PcPlusReg(_)) {
            self.mov_k(T0, self.b.insns[self.i].pc);
            self.a.add(false, 0, 0, T0);
        }
        Some(())
    }

    /// RETS for a `CALL` returning to `r`: the loop top instead when the call is a loop
    /// bottom (p. 8-128; `emit::loop_fallthrough_value`). Clobbers w0, w1, T0, T1.
    fn store_rets(&mut self, r: u32) {
        if self.b.bottom {
            self.loop_value();
            self.a
                .mem_imm(Mem::StrW, 0, REGS, off(offset_of!(Regs, rets)));
        } else {
            self.mov_k(T0, r);
            self.a
                .mem_imm(Mem::StrW, T0, REGS, off(offset_of!(Regs, rets)));
        }
    }

    /// The `func_entry` report of a `CALL` to `t` ([`super::p_entry`]), after RETS is
    /// written and before the stop check (`end_block_inner`): the budget is the block's.
    fn call_hook(&mut self, t: Tgt) -> Option<()> {
        let old = self.a.set_tag(cat::CONTROL);
        match t {
            Tgt::Static(a) => self.a.mov_imm_x(0, u64::from(a)),
            _ => self.target_w0(t)?,
        }
        self.a.mov_imm_x(T0, self.stubs.p_entry);
        self.a.bl_abs(self.stubs.leaf);
        self.a.set_tag(old);
        Some(())
    }

    fn jump(&mut self, t: Tgt, ret: Option<u32>) -> Option<()> {
        let i = self.i;
        let hook = ret.is_some() && self.b.func_entry;
        match t {
            Tgt::Static(a) => {
                if a & 1 != 0 {
                    return None;
                }
                if let Some(r) = ret {
                    self.store_rets(r);
                }
                if hook {
                    self.call_hook(t)?;
                }
                self.exit_charge(true);
                self.stop_check(Some(a));
                self.go_static(a);
            }
            Tgt::Reg(_) | Tgt::PcPlusReg(_) => {
                self.target_w0(t)?;
                let ex = self.exit_before(i);
                self.a.tb(true, 0, 0, ex);
                if let Some(r) = ret {
                    self.store_rets(r);
                    if hook {
                        self.call_hook(t)?;
                    }
                    self.target_w0(t)?;
                }
                self.exit_charge(true);
                self.stop_check(None);
                self.go_dynamic();
            }
        }
        Some(())
    }

    /// The hardware-loop logic at the bottom after a fall-through (PRM pp. 4-28, 4-29;
    /// `Interp::loop_fallthrough`) leaving the address to continue at in w0: unit 1 first, a
    /// loop-back at LC >= 2 with the decrement, a decrement to 0 at LC == 1; unit 0 only when
    /// unit 1 did not loop back. Clobbers w1, T0, T1; no flags.
    fn loop_value(&mut self) {
        let old = self.a.set_tag(cat::LOOP);
        let d = self.b.insns[self.len() - 1];
        let lb = offset_of!(Regs, lb);
        let lt = offset_of!(Regs, lt);
        let lc = offset_of!(Regs, lc);
        let done = self.a.label();
        self.mov_k(0, d.next);
        for u in [1usize, 0] {
            let after = self.a.label();
            self.mov_k(1, d.pc);
            self.a.mem_imm(Mem::LdrW, T0, REGS, rgo(lb, u));
            self.a.sub(false, T0, T0, 1);
            self.a.cb(true, false, T0, after);
            self.a.mem_imm(Mem::LdrW, T0, REGS, rgo(lc, u));
            self.a.lsr_imm(false, 1, T0, 1);
            let dec = self.a.label();
            self.a.cb(false, false, 1, dec);
            self.a.sub_imm(false, T0, T0, 1);
            self.a.mem_imm(Mem::StrW, T0, REGS, rgo(lc, u));
            self.a.mem_imm(Mem::LdrW, 0, REGS, rgo(lt, u));
            self.a.b(done);
            self.a.bind(dec);
            self.a.sub_imm(false, 1, T0, 1);
            self.a.cb(true, false, 1, after);
            self.a.mem_imm(Mem::StrW, ZR, REGS, rgo(lc, u));
            self.a.bind(after);
        }
        self.a.bind(done);
        self.a.set_tag(old);
    }

    /// The hardware-loop logic at the bottom after a fall-through (PRM pp. 4-28, 4-29;
    /// `emit::loop_fallthrough_dynamic`) for `units` in order, then the successor.
    fn bottom_tail(&mut self, units: &[usize]) -> Option<()> {
        self.a.set_tag(cat::LOOP);
        let d = self.b.insns[self.len() - 1];
        let pc_last = d.pc;
        let lb = offset_of!(Regs, lb);
        let lt = offset_of!(Regs, lt);
        let lc = offset_of!(Regs, lc);
        let fall = self.a.label();
        let back = self.a.label();
        for &u in units {
            let after = self.a.label();
            self.mov_k(T1, pc_last);
            self.a.mem_imm(Mem::LdrW, T0, REGS, rgo(lb, u));
            self.a.sub(false, T0, T0, T1);
            self.a.cb(true, false, T0, after);
            self.a.mem_imm(Mem::LdrW, T0, REGS, rgo(lc, u));
            self.a.lsr_imm(false, 0, T0, 1);
            let dec = self.a.label();
            self.a.cb(false, false, 0, dec);
            self.a.sub_imm(false, T0, T0, 1);
            self.a.mem_imm(Mem::StrW, T0, REGS, rgo(lc, u));
            self.a.mem_imm(Mem::LdrW, 0, REGS, rgo(lt, u));
            self.a.b(back);
            self.a.bind(dec);
            self.a.sub_imm(false, 0, T0, 1);
            self.a.cb(true, false, 0, after);
            self.a.mem_imm(Mem::StrW, ZR, REGS, rgo(lc, u));
            self.a.bind(after);
        }
        self.a.b(fall);
        self.a.set_tag(cat::LOOP);
        // Loop-back to w0: a stop point unless it is the fall-through address.
        self.a.bind(back);
        self.mov_k(T0, d.next);
        self.a.sub(false, T0, 0, T0);
        self.a.cb(false, false, T0, fall);
        self.stop_check(None);
        self.a.set_tag(cat::LOOP);
        if self.form == Form::Fast && self.b.chain {
            self.mov_k(T0, self.b.start);
            self.a.sub(false, T0, 0, T0);
            let e = self.entry;
            self.a.cb(false, false, T0, e);
        }
        self.go_dynamic();
        self.a.bind(fall);
        if d.term {
            self.stop_check(Some(d.next));
        }
        self.go_static(d.next);
        Some(())
    }

    // ---- instructions -----------------------------------------------------------------------

    fn insn(&mut self, p: Plan) -> Option<()> {
        let d = self.b.insns[self.i];
        match p {
            Plan::Push { src } => return self.push(src),
            Plan::PushSys { r } => return self.push_sys(r),
            Plan::PopSys { r } => return self.pop_sys(r),
            Plan::Pop { dst } => return self.pop(dst),
            Plan::PushMulti { d, p } => return self.push_multi(d, p),
            Plan::PopMulti { d, p } => return self.pop_multi(d, p),
            Plan::Link { frame } => return self.link(frame),
            Plan::Unlink => return self.unlink(),
            Plan::Lsetup {
                unit,
                top,
                bottom,
                count,
                skip: _,
            } => return self.lsetup(unit, top, bottom, count),
            _ => {}
        }
        // Slot 0, then memory slots.
        let mut slots: Vec<Plan> = vec![p];
        if let Some(par) = d.par {
            slots.extend(par.iter().copied());
        }
        self.sched(&slots)
    }

    /// Run an instruction's slots as the interpreter does with every read seeing the values
    /// from before it: probes first, then the parts in an order where no part reads a register
    /// an earlier one wrote (a write that would be read later goes through scratch).
    fn sched(&mut self, slots: &[Plan]) -> Option<()> {
        let i = self.i;
        let mut ops: Vec<Plan> = Vec::new();
        let mut mems: Vec<MemSlot> = Vec::new();
        let mut dags: Vec<Plan> = Vec::new();
        for (k, s) in slots.iter().enumerate() {
            match *s {
                Plan::Load {
                    dst,
                    addr,
                    width,
                    signed,
                } => mems.push(MemSlot {
                    load: true,
                    width,
                    signed,
                    val: dst,
                    addr,
                    areg: ZR,
                    areg_guest: None,
                }),
                Plan::Store { src, addr, width } => mems.push(MemSlot {
                    load: false,
                    width,
                    signed: false,
                    val: src,
                    addr,
                    areg: ZR,
                    areg_guest: None,
                }),
                Plan::DagMod { .. } => dags.push(*s),
                Plan::Nop if k > 0 => {}
                _ if k == 0 => ops.push(*s),
                _ => return None,
            }
        }
        if !matches!(mems.iter().map(|m| m.width).max(), None | Some(1 | 2 | 4)) {
            return None;
        }
        // Probe phase: addresses from the old registers, every probe before any effect.
        for m in mems.iter_mut() {
            let (r, g) = self.address(m.addr)?;
            m.areg = r;
            m.areg_guest = g;
        }
        // A miss: a lone plain access through the helpers themselves (`lean_miss`), anything
        // else through the call-out.
        let lean = ops.is_empty() && dags.is_empty() && mems.len() == 1 && slots.len() == 1;
        for (k, m) in mems.iter().enumerate() {
            let lean = if lean { self.lean_miss(m) } else { None };
            let ex = match lean {
                Some(l) => l,
                None => self.exit_priced(i, k as u64),
            };
            self.probe(m.areg, m.width, !m.load, ex);
        }
        // Parts and their register sets.
        let mut parts: Vec<(Part, u64, u64)> = Vec::new();
        for op in &ops {
            let (r, w) = op_sets(op)?;
            parts.push((Part::Op(*op), r, w));
        }
        for (k, m) in mems.iter().enumerate() {
            let mut r = m.areg_guest.map_or(0, rid);
            let mut w = 0;
            if m.load {
                w |= opnd_writes(m.val)?;
                if !matches!(m.val, Opnd::Reg(_)) {
                    r |= opnd_reads(m.val)?;
                }
            } else {
                r |= opnd_reads(m.val)?;
            }
            parts.push((Part::Mem(k), r, w));
            if let Some((pr, pw)) = post_sets(m.addr)? {
                parts.push((Part::Post(k), pr, pw));
            }
        }
        for (k, dg) in dags.iter().enumerate() {
            let Plan::DagMod { n, post } = *dg else {
                unreachable!()
            };
            let (pr, pw) = post_sets(AddrPlan::Post(Loc::Off(rgo(offset_of!(Regs, i), n)), post))?
                .unwrap_or((0, 0));
            parts.push((Part::Post(100 + k), pr, pw));
        }
        // Greedy order: a part whose writes no remaining part reads; memory parts in order.
        let mut order: Vec<(usize, bool)> = Vec::new();
        let mut left: Vec<usize> = (0..parts.len()).collect();
        while !left.is_empty() {
            let mem_ok = |j: usize, left: &Vec<usize>| match parts[j].0 {
                Part::Mem(k) => !left
                    .iter()
                    .any(|&q| matches!(parts[q].0, Part::Mem(k2) if k2 < k)),
                _ => true,
            };
            let pick = left.iter().position(|&j| {
                mem_ok(j, &left) && left.iter().all(|&q| q == j || parts[j].2 & parts[q].1 == 0)
            });
            let (idx, deferred) = match pick {
                Some(x) => (x, false),
                None => (left.iter().position(|&j| mem_ok(j, &left))?, true),
            };
            order.push((left[idx], deferred));
            left.remove(idx);
        }
        let mut commits: Vec<(Opnd, R)> = Vec::new();
        for (j, deferred) in order {
            let before = self.free;
            let ncommit = commits.len();
            let is_store = matches!(parts[j].0, Part::Mem(k) if !mems[k].load);
            match parts[j].0 {
                Part::Op(p) => {
                    let w = self.op(p, deferred)?;
                    commits.extend(w);
                }
                Part::Mem(k) => {
                    let m = mems[k];
                    if m.load {
                        let direct = !deferred
                            && matches!(m.val, Opnd::Reg(Loc::Off(o)) if pinned(o).is_some());
                        let t = if direct {
                            self.dst(m.val, ZR)
                        } else {
                            self.alloc()?
                        };
                        self.access(&m, t);
                        if !direct {
                            if deferred {
                                commits.push((m.val, t));
                            } else {
                                self.wr(m.val, t)?;
                            }
                        }
                    } else {
                        let t = self.alloc()?;
                        let v = self.rd(m.val, t)?;
                        self.access(&m, v);
                    }
                }
                Part::Post(k) => {
                    let (ptr, post) = if k >= 100 {
                        let Plan::DagMod { n, post } = dags[k - 100] else {
                            unreachable!()
                        };
                        (Loc::Off(rgo(offset_of!(Regs, i), n)), post)
                    } else {
                        match mems[k].addr {
                            AddrPlan::Post(l, p) => (l, p),
                            _ => unreachable!(),
                        }
                    };
                    let w = self.post(ptr, post, deferred)?;
                    commits.extend(w);
                }
            }
            // Scratch a part used is free again unless it holds a deferred write.
            if commits.len() == ncommit || is_store {
                self.free = before;
            }
        }
        for (o, r) in commits {
            self.wr(o, r)?;
        }
        Some(())
    }

    /// The address of an access into a register (a pinned pointer itself when the address is
    /// the pointer), and the guest register it is when so.
    fn address(&mut self, a: AddrPlan) -> Option<(R, Option<u32>)> {
        self.a.set_tag(cat::ACCESS);
        Some(match a {
            AddrPlan::Plain(o) => {
                if let Opnd::Reg(Loc::Off(off)) = o {
                    if let Some(h) = pinned(off) {
                        return Some((h, Some(off)));
                    }
                }
                let t = self.alloc()?;
                (self.rd(o, t)?, None)
            }
            AddrPlan::Post(l, _) => {
                let off = loc_off(l)?;
                match pinned(off) {
                    Some(h) => (h, Some(off)),
                    None => {
                        let t = self.alloc()?;
                        self.a.mem_imm(Mem::LdrW, t, REGS, off);
                        (t, None)
                    }
                }
            }
            AddrPlan::Offset(x, y) => {
                let t = self.alloc()?;
                let xr = self.rd(x, t)?;
                match y {
                    Opnd::Imm(k) if (k as i32).unsigned_abs() < (1 << 24) => {
                        self.a.add_k(false, t, xr, i64::from(k as i32))
                    }
                    _ => {
                        let u = self.alloc()?;
                        let yr = self.rd(y, u)?;
                        self.a.add(false, t, xr, yr);
                    }
                }
                (t, None)
            }
            AddrPlan::FpMinus(k) => {
                let t = self.alloc()?;
                self.a.add_k(false, t, RMAP[15], -i64::from(k));
                (t, None)
            }
            _ => return None,
        })
    }

    /// The page-flag map probe (`map.rs`): fall through on a hit; the cold path takes the
    /// second chance (`R_IN`/`W_IN`, the access wholly in its page) or leaves before the
    /// instruction.
    fn probe(&mut self, addr: R, width: u32, write: bool, exit: Label) {
        if self.b.charge.is_some() && !crate::translate::timed::EXACT_DATA {
            return self.line_probe(addr, width, write, exit);
        }
        let old = self.a.set_tag(cat::PROBE);
        let bit = if write { map::W } else { map::R }.trailing_zeros();
        let bit_in = if write { map::W_IN } else { map::R_IN }.trailing_zeros();
        self.a.lsr_imm(false, T0, addr, map::PAGE_SHIFT);
        self.a.mem_reg(Mem::Ldrb, T0, MAP, T0);
        let cold = self.a.label();
        let back = self.a.label();
        self.a.tb(false, T0, bit, cold);
        // The timed translator: a priced page (`map::T`) takes the inline tag test.
        let tag = (self.b.charge.is_some() && crate::translate::timed::EXACT_DATA)
            .then(|| self.a.label());
        if let Some(t) = tag {
            self.a.tb(true, T0, map::T.trailing_zeros(), t);
        }
        self.a.bind(back);
        let was = self.a.cold(true);
        if let Some(t) = tag {
            self.a.bind(t);
            self.tag_test(addr, width, write, back, exit);
        }
        self.a.bind(cold);
        self.a.tb(false, T0, bit_in, exit);
        if width > 1 {
            self.a.ubfx(false, T1, addr, 0, map::PAGE_SHIFT);
            self.a.add_imm(false, T1, T1, width - 1);
            self.a.lsr_imm(false, T1, T1, map::PAGE_SHIFT);
            self.a.cb(true, false, T1, exit);
        }
        self.a.b(back);
        self.a.cold(was);
        self.a.set_tag(old);
    }

    /// [`Self::probe`] under the timed translator's estimate: the line map's byte (`map::Lines`)
    /// allows the access only when the recent-line table holds its line, so the hot path tests
    /// one bit and takes EST-DATA-HIT off x7 on a priced page (`map::E`); the rest is
    /// `PinTier::line_stub`'s. Where no value scratch register is free, a priced access costs
    /// EST-DATA-MISS and leaves the table alone. No flags.
    fn line_probe(&mut self, addr: R, width: u32, write: bool, exit: Label) {
        let [hit, miss] = self.b.charge.expect("priced").data_ticks;
        let old = self.a.set_tag(cat::PROBE);
        let saved = self.free;
        let fixed = self.alloc().is_none();
        self.free = saved;
        self.est_fixed |= fixed;
        let bit = if write { map::W } else { map::R }.trailing_zeros();
        self.a.lsr_imm(false, T0, addr, map::LINE_SHIFT);
        self.a.mem_reg(Mem::Ldrb, T0, MAP, T0);
        let cold = self.a.label();
        let back = self.a.label();
        self.a.tb(false, T0, bit, cold);
        let price = if fixed { miss } else { hit };
        if price != 0 {
            self.a.set_tag(cat::ACCOUNT);
            self.a.tb(false, T0, map::E.trailing_zeros(), back);
            self.add_any(BUD, BUD, -TICK * price as i64, T1);
            self.a.set_tag(cat::PROBE);
        }
        self.a.bind(back);
        let was = self.a.cold(true);
        self.a.bind(cold);
        self.a.mov_w(T1, addr);
        // x30 may be a value scratch register.
        self.a.mov_x(T0, 30);
        let stub = self.stubs.line[super::line_stub_index(width, write, fixed)];
        self.a.bl_abs(stub);
        self.a.mov_x(30, T0);
        self.a.cb(true, false, T1, exit);
        self.a.b(back);
        self.a.cold(was);
        self.a.set_tag(old);
    }

    /// The timed translator's inline hit test of a priced page (`map::T`, flags in T0;
    /// Cranelift's `emit::Emitter::tag_test`): on to `hit` (the host access) when the data
    /// cache's tags hold the line (for a store, dirty) and no fill of it is in flight; else the
    /// model prices the access first (`timed::h_price`, through the leaf thunk, the value
    /// scratch kept in `Ctx::pin_save`), then on to `hit`. With no two value scratch registers
    /// free, to `miss` (the call-out). No flags (the guest's are in NZCV).
    fn tag_test(&mut self, addr: R, width: u32, write: bool, hit: Label, miss: Label) {
        let saved = self.free;
        let (Some(r), Some(s)) = (self.alloc(), self.alloc()) else {
            self.free = saved;
            self.a.b(miss);
            return;
        };
        let price = self.a.label();
        // T0 = ctx + 8 * block: the context's array entries for this page's cache block.
        self.a.ubfx(true, s, T0, map::B.trailing_zeros(), 1);
        self.a.mem_imm(Mem::LdrX, T0, SP, Frame::CTX);
        self.a.addsub_sh(true, false, false, T0, T0, s, Sh::Lsl, 3);
        self.a
            .mem_imm(Mem::LdrX, T1, T0, off(offset_of!(Ctx, dtags)));
        self.a.ubfx(false, s, addr, 5, 8);
        self.a.addsub_sh(true, false, false, T1, T1, s, Sh::Lsl, 3);
        self.a.lsr_imm(false, r, addr, 5);
        let way1 = self.a.label();
        let found = self.a.label();
        // Way 0, then way 1: `s` the way's index (0 or 1) once found.
        self.a.mem_imm(Mem::LdrW, s, T1, 0);
        self.a.eor(false, s, s, r);
        self.a.cb(true, false, s, way1);
        self.a.b(found);
        self.a.bind(way1);
        self.a.mem_imm(Mem::LdrW, s, T1, 4);
        self.a.eor(false, s, s, r);
        self.a.cb(true, false, s, price);
        self.a.mov_imm_x(s, 1);
        self.a.bind(found);
        if write {
            // dirty[2 * set + way]
            self.a
                .mem_imm(Mem::LdrX, T1, T0, off(offset_of!(Ctx, ddirty)));
            self.a.add(true, T1, T1, s);
            self.a.ubfx(false, s, addr, 5, 8);
            self.a.addsub_sh(true, false, false, T1, T1, s, Sh::Lsl, 1);
            self.a.mem_imm(Mem::Ldrb, s, T1, 0);
            self.a.cb(false, false, s, price);
        }
        // No fill of the line in flight.
        self.a.mem_imm(Mem::LdrX, T0, SP, Frame::CTX);
        self.a
            .mem_imm(Mem::LdrX, T0, T0, off(offset_of!(Ctx, dfill)));
        self.a.mem_imm(Mem::LdrW, s, T0, 0);
        self.a.eor(false, s, s, r);
        self.a.cb(false, false, s, price);
        self.a.b(hit);
        // The price: x0-x4 and x30 kept in the context across the leaf call; `ctx.budget` the
        // budget before the instruction, x7 from it after.
        self.a.bind(price);
        let before = self.refund(self.i, true);
        let save = off(offset_of!(Ctx, pin_save));
        self.a.mem_imm(Mem::LdrX, T0, SP, Frame::CTX);
        self.a.add_k(true, T1, T0, i64::from(save));
        self.a.pair(false, 0, 1, T1, 0, false, false);
        self.a.pair(false, 2, 3, T1, 16, false, false);
        self.a.pair(false, 4, 30, T1, 32, false, false);
        self.a.mem_imm(Mem::LdrX, T1, SP, Frame::BADJ);
        self.a.add(true, T1, BUD, T1);
        self.add_any(T1, T1, before, 2);
        self.a
            .mem_imm(Mem::StrX, T1, T0, off(offset_of!(Ctx, budget)));
        if addr != 0 {
            self.a.mov_w(0, addr);
        }
        let pc = self.b.insns[self.i].pc;
        let own = (self.units(self.i + 1) - self.units(self.i)) as u64 / UNIT as u64;
        self.a.mov_imm_x(
            1,
            u64::from(width)
                | if write { 8 } else { 0 }
                | own.min(0xff_ffff) << 8
                | u64::from(pc) << 32,
        );
        self.a
            .mov_imm_x(T0, crate::translate::timed::h_price as *const () as u64);
        self.a.bl_abs(self.stubs.leaf);
        self.a.mem_imm(Mem::LdrX, T0, SP, Frame::CTX);
        self.a
            .mem_imm(Mem::LdrX, BUD, T0, off(offset_of!(Ctx, budget)));
        self.a.mem_imm(Mem::LdrX, T1, SP, Frame::BADJ);
        self.a.sub(true, BUD, BUD, T1);
        self.add_any(BUD, BUD, -before, T1);
        self.a.mem_imm(Mem::LdrX, T0, SP, Frame::CTX);
        self.a.add_k(true, T1, T0, i64::from(save));
        self.a.pair(true, 0, 1, T1, 0, false, false);
        self.a.pair(true, 2, 3, T1, 16, false, false);
        self.a.pair(true, 4, 30, T1, 32, false, false);
        self.a.b(hit);
        self.free = saved;
    }

    fn access(&mut self, m: &MemSlot, v: R) {
        let old = self.a.set_tag(cat::ACCESS);
        let op = match (m.load, m.width, m.signed) {
            (true, 1, false) => Mem::Ldrb,
            (true, 1, true) => Mem::Ldrsb,
            (true, 2, false) => Mem::Ldrh,
            (true, 2, true) => Mem::Ldrsh,
            (true, _, _) => Mem::LdrW,
            (false, 1, _) => Mem::Strb,
            (false, 2, _) => Mem::Strh,
            (false, _, _) => Mem::StrW,
        };
        self.a.mem_uxtw(op, v, ARENA, m.areg);
        self.a.set_tag(old);
    }

    /// A pointer update; returns a deferred write when asked. A pinned pointer is updated in
    /// place; an index register (in `Regs`) is computed in T0 and stored.
    fn post(&mut self, ptr: Loc, post: Post, deferred: bool) -> Option<Vec<(Opnd, R)>> {
        self.a.set_tag(cat::ACCESS);
        let off = loc_off(ptr)?;
        let dst_op = Opnd::Reg(ptr);
        let pin = pinned(off);
        // The new value goes to `t`: the pointer itself, or T0.
        let t = match pin {
            Some(h) if !deferred => h,
            _ => T0,
        };
        match pin {
            Some(h) => {
                if t != h {
                    self.a.mov_w(t, h);
                }
            }
            None => self.a.mem_imm(Mem::LdrW, T0, REGS, off),
        }
        match post {
            Post::Plain(l, k) => {
                if loc_off(l)? != off {
                    return None;
                }
                self.a.add_k(false, t, t, i64::from(k));
            }
            Post::PlainReg(l, m) => {
                if loc_off(l)? != off {
                    return None;
                }
                let mo = loc_off(m)?;
                let mr = match pinned(mo) {
                    Some(h) => h,
                    None => {
                        self.a.mem_imm(Mem::LdrW, T1, REGS, mo);
                        T1
                    }
                };
                self.a.add(false, t, t, mr);
            }
            Post::Dag(n, k) => {
                if t != T0 {
                    return None;
                }
                self.dag(None, i64::from(k), n)?;
            }
            Post::DagReg(n, m) => {
                if t != T0 {
                    return None;
                }
                let mo = loc_off(m)?;
                let mr = match pinned(mo) {
                    Some(h) => h,
                    None => {
                        self.a.mem_imm(Mem::LdrW, T1, REGS, mo);
                        T1
                    }
                };
                self.dag(Some(mr), 0, n)?;
            }
        }
        if deferred {
            let r = self.alloc()?;
            self.a.mov_w(r, t);
            return Some(vec![(dst_op, r)]);
        }
        if t == T0 {
            match pin {
                Some(h) => self.a.mov_w(h, T0),
                None => self.a.mem_imm(Mem::StrW, T0, REGS, off),
            }
        }
        Some(Vec::new())
    }

    /// `dag::modify` of index register `n` in T0 (the index, zero-extended), by `m` (T1 or a
    /// pinned register, sign-extended) or the constant `k`, in 64 bits and without flags.
    fn dag(&mut self, m: Option<R>, k: i64, n: usize) -> Option<()> {
        let l = self.alloc()?;
        let b = self.alloc()?;
        self.a
            .mem_imm(Mem::LdrW, l, REGS, rgo(offset_of!(Regs, l), n));
        self.a
            .mem_imm(Mem::LdrW, b, REGS, rgo(offset_of!(Regs, b), n));
        self.a.mov_w(T0, T0);
        match m {
            Some(mr) => self.a.addsub_ext(false, false, T0, T0, mr, Ext::Sxtw, 0),
            None => self.a.add_k(true, T0, T0, k),
        }
        let done = self.a.label();
        let up = |e: &mut Self| {
            // nv >= b + l  ->  nv - l
            e.a.add(true, T1, b, l);
            e.a.sub(true, T1, T0, T1);
            let skip = e.a.label();
            e.a.tb(true, T1, 63, skip);
            e.a.sub(true, T0, T0, l);
            e.a.bind(skip);
        };
        let down = |e: &mut Self| {
            // nv < b  ->  nv + l
            e.a.sub(true, T1, T0, b);
            let skip = e.a.label();
            e.a.tb(false, T1, 63, skip);
            e.a.add(true, T0, T0, l);
            e.a.bind(skip);
        };
        match m {
            Some(mr) => {
                let neg = self.a.label();
                self.a.tb(true, mr, 31, neg);
                up(self);
                self.a.b(done);
                self.a.bind(neg);
                down(self);
            }
            None if k >= 0 => up(self),
            None => down(self),
        }
        self.a.bind(done);
        Some(())
    }

    // ---- stack forms ----------------------------------------------------------------------------

    fn sp(&self) -> R {
        RMAP[14]
    }

    fn push(&mut self, src: Opnd) -> Option<()> {
        let ex = self.exit_before(self.i);
        let a = self.alloc()?;
        self.a.sub_imm(false, a, self.sp(), 4);
        self.probe(a, 4, true, ex);
        let v = self.rd(src, LAZY)?;
        self.a.mem_uxtw(Mem::StrW, v, ARENA, a);
        self.a.mov_w(self.sp(), a);
        Some(())
    }

    /// IPEND[4] (nesting) as `exec_slot` changes it before an access of RETI.
    fn nesting(&mut self, disable: bool) {
        let off = off(offset_of!(Regs, ipend));
        self.a.mem_imm(Mem::LdrW, T0, REGS, off);
        let m = u64::from(crate::interp::cec::DISABLE);
        if disable {
            self.a.logic_imm(false, 1, T0, T0, m);
        } else {
            self.a.logic_imm(false, 0, T0, T0, !m & 0xffff_ffff);
        }
        self.a.mem_imm(Mem::StrW, T0, REGS, off);
    }

    /// `[--SP] = ASTAT` (the word as `Interp::val` reads it: x8 with NZCV's flags) or
    /// `[--SP] = RETI` (IPEND[4] cleared first).
    fn push_sys(&mut self, r: SysReg) -> Option<()> {
        let ex = self.exit_before(self.i);
        let a = self.alloc()?;
        self.a.sub_imm(false, a, self.sp(), 4);
        self.probe(a, 4, true, ex);
        let v = self.alloc()?;
        match r {
            SysReg::Astat => {
                self.a.mrs_nzcv(T0);
                self.mov_k(T1, !0x0100_100f_u32);
                self.a.and(false, v, AST, T1);
                for (from, to) in [
                    (31u32, &[1u32][..]),
                    (30, &[0]),
                    (29, &[12, 2]),
                    (28, &[24, 3]),
                ] {
                    self.a.ubfx(true, T1, T0, from, 1);
                    for &b in to {
                        self.a.bfi(false, v, T1, b, 1);
                    }
                }
            }
            SysReg::Reti => {
                self.nesting(false);
                self.a
                    .mem_imm(Mem::LdrW, v, REGS, off(offset_of!(Regs, reti)));
            }
        }
        self.a.mem_uxtw(Mem::StrW, v, ARENA, a);
        self.a.mov_w(self.sp(), a);
        Some(())
    }

    /// `ASTAT = [SP++]` (leaving before it when the word's AC0/V copies differ, which NZCV
    /// cannot hold) or `RETI = [SP++]` (IPEND[4] set first).
    fn pop_sys(&mut self, r: SysReg) -> Option<()> {
        let ex = self.exit_before(self.i);
        let sp = self.sp();
        self.probe(sp, 4, false, ex);
        let v = self.alloc()?;
        self.a.mem_uxtw(Mem::LdrW, v, ARENA, sp);
        match r {
            SysReg::Astat => {
                let ex = self.exit_priced(self.i, 1);
                for (a, b) in [(12u32, 2u32), (24, 3)] {
                    self.a.ubfx(false, T0, v, a, 1);
                    self.a.ubfx(false, T1, v, b, 1);
                    self.a.sub(false, T0, T0, T1);
                    self.a.cb(true, false, T0, ex);
                }
                self.a.mov_w(AST, v);
                self.a.mov_w(T1, ZR);
                for (bit, at) in [(1u32, 31u32), (0, 30), (12, 29), (24, 28)] {
                    self.a.ubfx(false, T0, AST, bit, 1);
                    self.a.bfi(false, T1, T0, at, 1);
                }
                self.a.msr_nzcv(T1);
            }
            SysReg::Reti => {
                self.nesting(true);
                self.a
                    .mem_imm(Mem::StrW, v, REGS, off(offset_of!(Regs, reti)));
            }
        }
        self.a.add_imm(false, sp, sp, 4);
        Some(())
    }

    fn pop(&mut self, dst: Opnd) -> Option<()> {
        let ex = self.exit_before(self.i);
        let sp = self.sp();
        self.probe(sp, 4, false, ex);
        let t = self.alloc()?;
        let v = self.dst(dst, t);
        if v == sp {
            return None;
        }
        self.a.mem_uxtw(Mem::LdrW, v, ARENA, sp);
        self.a.add_imm(false, sp, sp, 4);
        self.wr(dst, v)
    }

    fn multi(d: u8, p: u8) -> Vec<u32> {
        let mut v: Vec<u32> = (d..8)
            .map(|k| rgo(offset_of!(Regs, r), k as usize))
            .collect();
        v.extend((p..6).map(|k| rgo(offset_of!(Regs, p), k as usize)));
        v
    }

    fn push_multi(&mut self, d: u8, p: u8) -> Option<()> {
        let regs = Self::multi(d, p);
        let n = regs.len() as u32;
        if n == 0 {
            return None;
        }
        let sp = self.sp();
        let lo = self.alloc()?;
        let hi = self.alloc()?;
        if self.b.charge.is_some() {
            // The timed translator prices every access (`tag_test`), in the interpreter's
            // order: the highest address first.
            for k in 0..n {
                self.a.sub_imm(false, hi, sp, 4 * (k + 1));
                let ex = self.exit_priced(self.i, u64::from(k));
                self.probe(hi, 4, true, ex);
            }
        } else {
            let ex = self.exit_before(self.i);
            self.a.sub_imm(false, lo, sp, 4 * n);
            self.a.sub_imm(false, hi, sp, 4);
            self.probe(lo, 4, true, ex);
            self.probe(hi, 4, true, ex);
        }
        self.a.sub_imm(false, lo, sp, 4 * n);
        // In the interpreter's order: D lowest first at the highest address.
        for (k, &o) in regs.iter().enumerate() {
            let h = pinned(o)?;
            let at = 4 * (k as u32 + 1);
            self.a.sub_imm(false, T0, sp, at);
            self.a.mem_uxtw(Mem::StrW, h, ARENA, T0);
        }
        self.a.mov_w(sp, lo);
        Some(())
    }

    fn pop_multi(&mut self, d: u8, p: u8) -> Option<()> {
        let regs = Self::multi(d, p);
        let n = regs.len() as u32;
        if n == 0 {
            return None;
        }
        let sp = self.sp();
        let hi = self.alloc()?;
        if self.b.charge.is_some() {
            // The timed translator prices every access (`tag_test`), in the interpreter's
            // order: up from SP.
            for k in 0..n {
                self.a.add_imm(false, hi, sp, 4 * k);
                let ex = self.exit_priced(self.i, u64::from(k));
                self.probe(hi, 4, false, ex);
            }
        } else {
            let ex = self.exit_before(self.i);
            self.a.add_imm(false, hi, sp, 4 * (n - 1));
            self.probe(sp, 4, false, ex);
            self.probe(hi, 4, false, ex);
        }
        // P highest first from SP, then D highest first.
        let base = self.alloc()?;
        self.a.mov_w(base, sp);
        for (k, &o) in regs.iter().rev().enumerate() {
            let h = pinned(o)?;
            if h == sp {
                return None;
            }
            if k == 0 {
                self.a.mem_uxtw(Mem::LdrW, h, ARENA, base);
            } else {
                self.a.add_imm(false, T0, base, 4 * k as u32);
                self.a.mem_uxtw(Mem::LdrW, h, ARENA, T0);
            }
        }
        self.a.add_imm(false, sp, base, 4 * n);
        Some(())
    }

    fn link(&mut self, frame: u32) -> Option<()> {
        let ex = self.exit_before(self.i);
        let sp = self.sp();
        let fp = RMAP[15];
        let a1 = self.alloc()?;
        let a2 = self.alloc()?;
        self.a.sub_imm(false, a1, sp, 4);
        self.a.sub_imm(false, a2, sp, 8);
        self.probe(a1, 4, true, ex);
        let ex = self.exit_priced(self.i, 1);
        self.probe(a2, 4, true, ex);
        self.a
            .mem_imm(Mem::LdrW, T1, REGS, off(offset_of!(Regs, rets)));
        self.a.mem_uxtw(Mem::StrW, T1, ARENA, a1);
        self.a.mem_uxtw(Mem::StrW, fp, ARENA, a2);
        self.a.mov_w(fp, a2);
        self.a.add_k(false, sp, a2, -i64::from(frame));
        Some(())
    }

    fn unlink(&mut self) -> Option<()> {
        let ex = self.exit_before(self.i);
        let sp = self.sp();
        let fp = RMAP[15];
        let a2 = self.alloc()?;
        self.a.add_imm(false, a2, fp, 4);
        self.probe(fp, 4, false, ex);
        let ex = self.exit_priced(self.i, 1);
        self.probe(a2, 4, false, ex);
        let nfp = self.alloc()?;
        self.a.mem_uxtw(Mem::LdrW, nfp, ARENA, fp);
        self.a.mem_uxtw(Mem::LdrW, T1, ARENA, a2);
        self.a
            .mem_imm(Mem::StrW, T1, REGS, off(offset_of!(Regs, rets)));
        self.a.add_imm(false, sp, fp, 8);
        self.a.mov_w(fp, nfp);
        Some(())
    }

    fn lsetup(&mut self, unit: usize, top: u32, bottom: u32, count: Count) -> Option<()> {
        self.mov_k(T0, top);
        self.a
            .mem_imm(Mem::StrW, T0, REGS, rgo(offset_of!(Regs, lt), unit));
        self.mov_k(T0, bottom);
        self.a
            .mem_imm(Mem::StrW, T0, REGS, rgo(offset_of!(Regs, lb), unit));
        match count {
            Count::Keep => {}
            Count::Imm(v) => {
                self.mov_k(T0, v);
                self.a
                    .mem_imm(Mem::StrW, T0, REGS, rgo(offset_of!(Regs, lc), unit));
            }
            Count::Reg(l, half) => {
                let v = self.rd(Opnd::Reg(l), LAZY)?;
                if half {
                    self.a.lsr_imm(false, T0, v, 1);
                    self.a
                        .mem_imm(Mem::StrW, T0, REGS, rgo(offset_of!(Regs, lc), unit));
                } else {
                    self.a
                        .mem_imm(Mem::StrW, v, REGS, rgo(offset_of!(Regs, lc), unit));
                }
            }
        }
        Some(())
    }

    // ---- data operations ------------------------------------------------------------------------

    /// Slot 0's operation. With `deferred`, its register results go to scratch and are
    /// returned for the caller to write at the instruction's end.
    fn op(&mut self, p: Plan, deferred: bool) -> Option<Vec<(Opnd, R)>> {
        self.a.set_tag(cat::OP);
        let la = self.la();
        // A call-out inside a bundle would clobber the other slots' scratch values.
        let d_alone = self.b.insns[self.i].par.is_none();
        let mut out = Vec::new();
        // The result register for `dst`.
        macro_rules! res {
            ($dst:expr) => {{
                if deferred {
                    let t = self.alloc()?;
                    out.push(($dst, t));
                    t
                } else {
                    let d = self.dst($dst, ZR);
                    if d == ZR {
                        self.alloc()?
                    } else {
                        d
                    }
                }
            }};
        }
        macro_rules! fin {
            ($dst:expr, $r:expr) => {{
                if !deferred {
                    self.wr($dst, $r)?;
                }
            }};
        }
        match p {
            Plan::Nop => {}
            Plan::Mov { dst, src } => {
                let v = self.rd(src, LAZY)?;
                if deferred {
                    let u = self.alloc()?;
                    self.a.mov_w(u, v);
                    out.push((dst, u));
                } else {
                    self.wr(dst, v)?;
                }
            }
            Plan::MovCond { dst, src, when } => {
                let r = res!(dst);
                let cur = self.rd(dst, LAZY)?;
                if cur != r {
                    self.a.mov_w(r, cur);
                }
                let skip = self.a.label();
                self.a.tb(!when, AST, B_CC, skip);
                let v = self.rd(src, LAZY)?;
                self.a.mov_w(r, v);
                self.a.bind(skip);
                fin!(dst, r);
            }
            Plan::Alu32 { dst, a, b, op, sat } => {
                let x = self.rd(a, LAZY)?;
                let r = res!(dst);
                match op {
                    AluOp::Add | AluOp::Sub => {
                        let sub = op == AluOp::Sub;
                        match b {
                            Opnd::Imm(k) if k < 4096 => {
                                if sub {
                                    self.a.subs_imm(false, r, x, k);
                                } else {
                                    self.a.adds_imm(false, r, x, k);
                                }
                            }
                            Opnd::Imm(k) if k.wrapping_neg() < 4096 && k != 0x8000_0000 => {
                                if sub {
                                    self.a.adds_imm(false, r, x, k.wrapping_neg());
                                } else {
                                    self.a.subs_imm(false, r, x, k.wrapping_neg());
                                }
                            }
                            _ => {
                                let y = self.rd(b, LAZY)?;
                                if sub {
                                    self.a.subs(false, r, x, y);
                                } else {
                                    self.a.adds(false, r, x, y);
                                }
                            }
                        }
                        let cold = self.a.label();
                        let back = self.a.label();
                        self.a.set_tag(cat::FLAGS);
                        self.a.bcond(Cond::Vs, cold);
                        self.a.set_tag(cat::OP);
                        self.a.bind(back);
                        let was = self.a.cold(true);
                        self.a.bind(cold);
                        if sat {
                            // The operands' common sign is the wrapped result's opposite.
                            self.a.asr_imm(false, r, r, 31);
                            self.a.logic_imm(false, 2, r, r, 0x8000_0000);
                            self.cold_nzcv(Some(r), true, None, true);
                        }
                        self.set_vs();
                        self.a.b(back);
                        self.a.cold(was);
                    }
                    _ => {
                        let opc = match op {
                            AluOp::And => 0,
                            AluOp::Or => 1,
                            _ => 2,
                        };
                        let done = match b {
                            Opnd::Imm(k) => {
                                let opc2 = if opc == 0 && la != 0 { 3 } else { opc };
                                if self.a.logic_imm(false, opc2, r, x, u64::from(k)) {
                                    Some(opc2 == 3)
                                } else {
                                    None
                                }
                            }
                            _ => None,
                        };
                        let flagged = match done {
                            Some(f) => f,
                            None => {
                                let y = self.rd(b, LAZY)?;
                                let opc2 = if opc == 0 && la != 0 { 3 } else { opc };
                                self.a.logic_sh(false, opc2, false, r, x, y, Sh::Lsl, 0);
                                opc2 == 3
                            }
                        };
                        if !flagged && la != 0 {
                            self.a.set_tag(cat::FLAGS);
                            self.a.tst(false, r, r);
                            self.a.set_tag(cat::OP);
                        }
                    }
                }
                fin!(dst, r);
            }
            Plan::Not32 { dst, a } => {
                let x = self.rd(a, LAZY)?;
                let r = res!(dst);
                self.a.mvn_w(r, x);
                if la != 0 {
                    self.a.set_tag(cat::FLAGS);
                    self.a.tst(false, r, r);
                    self.a.set_tag(cat::OP);
                }
                fin!(dst, r);
            }
            Plan::Ext {
                dst,
                src,
                bits,
                signed,
            } => {
                let x = self.rd(src, LAZY)?;
                let r = res!(dst);
                if signed && bits < 32 {
                    self.a.ext_w(true, r, x, bits);
                } else if r != x {
                    self.a.mov_w(r, x);
                }
                if la != 0 {
                    self.a.set_tag(cat::FLAGS);
                    self.a.tst(false, r, r);
                    self.a.set_tag(cat::OP);
                }
                fin!(dst, r);
            }
            Plan::BitMod { dst, a, bit, kind } => {
                let Opnd::Imm(n) = bit else { return None };
                let x = self.rd(a, LAZY)?;
                let r = res!(dst);
                let m = 1u64 << (n & 31);
                let ok = match kind {
                    BitKind::Set => self.a.logic_imm(false, 1, r, x, m),
                    BitKind::Clr => self.a.logic_imm(false, 0, r, x, !m & 0xffff_ffff),
                    BitKind::Tgl => self.a.logic_imm(false, 2, r, x, m),
                };
                if !ok {
                    return None;
                }
                if la != 0 {
                    self.a.set_tag(cat::FLAGS);
                    self.a.tst(false, r, r);
                    self.a.set_tag(cat::OP);
                }
                fin!(dst, r);
            }
            Plan::BitTst { a, bit, neg } => {
                let Opnd::Imm(n) = bit else { return None };
                let x = self.rd(a, LAZY)?;
                self.a.ubfx(false, T0, x, n & 31, 1);
                if neg {
                    self.a.logic_imm(false, 2, T0, T0, 1);
                }
                self.a.bfi(true, AST, T0, B_CC, 1);
            }
            Plan::CcToReg { dst, neg } => {
                let r = res!(dst);
                self.a.ubfx(false, r, AST, B_CC, 1);
                if neg {
                    self.a.logic_imm(false, 2, r, r, 1);
                }
                fin!(dst, r);
            }
            Plan::CcFromReg { src } => {
                let x = self.rd(src, LAZY)?;
                self.a.clz(false, T0, x);
                self.a.lsr_imm(false, T0, T0, 5);
                self.a.logic_imm(false, 2, T0, T0, 1);
                self.a.bfi(true, AST, T0, B_CC, 1);
            }
            Plan::CcNot => {
                self.a.logic_imm(true, 2, AST, AST, 1 << B_CC);
            }
            Plan::CcStat { bit, op } => {
                let b = u32::from(bit);
                match b {
                    0 => self.a.cset(T0, Cond::Eq),
                    1 => self.a.cset(T0, Cond::Mi),
                    2 | 12 => self.a.cset(T0, Cond::Cs),
                    3 | 24 => self.a.cset(T0, Cond::Vs),
                    _ => self.a.ubfx(true, T0, AST, b, 1),
                }
                self.a.ubfx(true, T1, AST, B_CC, 1);
                match op {
                    1 => self.a.orr(false, T0, T0, T1),
                    2 => self.a.and(false, T0, T0, T1),
                    3 => self.a.eor(false, T0, T0, T1),
                    _ => {}
                }
                self.a.bfi(true, AST, T0, B_CC, 1);
            }
            Plan::Cmp { a, b, kind, flags } => self.cmp(a, b, kind, flags, la)?,
            Plan::PtrAdd { dst, a, b, shift } => {
                let x = self.rd(a, LAZY)?;
                let y = self.rd(b, LAZY)?;
                let r = res!(dst);
                self.a.add(false, r, x, y);
                if shift > 0 {
                    self.a.lsl_imm(false, r, r, u32::from(shift));
                }
                fin!(dst, r);
            }
            Plan::PtrAddShifted { dst, a, b, shift } => {
                let x = self.rd(a, LAZY)?;
                let y = self.rd(b, LAZY)?;
                let r = res!(dst);
                self.a
                    .addsub_sh(false, false, false, r, x, y, Sh::Lsl, u32::from(shift));
                fin!(dst, r);
            }
            Plan::PtrSub { dst, a, b } => {
                let x = self.rd(a, LAZY)?;
                let y = self.rd(b, LAZY)?;
                let r = res!(dst);
                self.a.sub(false, r, x, y);
                fin!(dst, r);
            }
            Plan::PtrShift { dst, a, left, n } => {
                let x = self.rd(a, LAZY)?;
                let r = res!(dst);
                if left {
                    self.a.lsl_imm(false, r, x, u32::from(n));
                } else {
                    self.a.lsr_imm(false, r, x, u32::from(n));
                }
                fin!(dst, r);
            }
            Plan::Mul { dst, a, b } => {
                let x = self.rd(a, LAZY)?;
                let y = self.rd(b, LAZY)?;
                let r = res!(dst);
                self.a.mul(false, r, x, y);
                fin!(dst, r);
            }
            Plan::Pack { dst, a, b } => {
                let h = self.rd(a, LAZY)?;
                let l = self.rd(b, LAZY)?;
                let r = res!(dst);
                self.a.logic_sh(false, 1, false, r, l, h, Sh::Lsl, 16);
                fin!(dst, r);
            }
            Plan::Rot32 { dst, a, n } => {
                let Opnd::Imm(i) = n else { return None };
                let n = (i as i32).clamp(-32, 32);
                let k = if n < 0 { n + 33 } else { n } as u32;
                let x = self.rd(a, LAZY)?;
                let r = res!(dst);
                if k == 0 || k == 33 {
                    if r != x {
                        self.a.mov_w(r, x);
                    }
                } else {
                    // v = CC:x (33 bits); rot = (v << k | v >> (33 - k)) & (2^33 - 1).
                    self.a.ubfx(true, T0, AST, B_CC, 1);
                    self.a.lsl_imm(true, T0, T0, 32);
                    self.a.addsub_ext(false, false, T0, T0, x, Ext::Uxtw, 0);
                    self.a.lsl_imm(true, T1, T0, k);
                    self.a.lsr_imm(true, T0, T0, 33 - k);
                    self.a.orr(true, T0, T0, T1);
                    self.a.mov_w(r, T0);
                    self.a.ubfx(true, T1, T0, 32, 1);
                    self.a.bfi(true, AST, T1, B_CC, 1);
                }
                fin!(dst, r);
            }
            Plan::SignBits { dst, a, half } => {
                let x = self.rd(a, LAZY)?;
                let r = self.alloc()?;
                if half {
                    self.a.ext_w(true, T0, x, 16);
                    self.a.cls(false, r, T0);
                    self.a.sub_imm(false, r, r, 16);
                } else {
                    self.a.cls(false, r, x);
                }
                if deferred {
                    out.push((dst, r));
                } else {
                    self.wr(dst, r)?;
                }
            }
            Plan::ShiftImm { dst, a, n, kind } => {
                let x = self.rd(a, LAZY)?;
                let r = res!(dst);
                let mag = n.clamp(0, 31) as u32;
                let back = self.a.label();
                match kind {
                    ShiftKind::Lsl => self.a.lsl_imm(false, r, x, mag),
                    ShiftKind::Lsr => self.a.lsr_imm(false, r, x, mag),
                    ShiftKind::Asr => self.a.asr_imm(false, r, x, mag),
                    ShiftKind::Asl { sat } => {
                        if mag == 0 {
                            if r != x {
                                self.a.mov_w(r, x);
                            }
                        } else {
                            let cold = self.a.label();
                            self.a.asr_imm(false, T0, x, 31 - mag);
                            self.a.logic_sh(false, 2, false, T0, T0, x, Sh::Asr, 31);
                            self.a.cb(true, false, T0, cold);
                            self.a.lsl_imm(false, r, x, mag);
                            let was = self.a.cold(true);
                            self.a.bind(cold);
                            if sat {
                                self.a.asr_imm(false, r, x, 31);
                                self.a.logic_imm(false, 2, r, r, 0x7fff_ffff);
                            } else {
                                self.a.lsl_imm(false, r, x, mag);
                            }
                            self.cold_nzcv(Some(r), true, None, true);
                            self.set_vs();
                            self.a.b(back);
                            self.a.cold(was);
                        }
                    }
                }
                self.nz_v0(r, la, None);
                self.a.bind(back);
                fin!(dst, r);
            }
            Plan::ShiftReg { dst, m, kind } => {
                let x = self.rd(dst, LAZY)?;
                let nr = self.rd(m, LAZY)?;
                let r = res!(dst);
                let big = self.a.label();
                let join = self.a.label();
                self.a.lsr_imm(false, T0, nr, 5);
                self.a.cb(true, false, T0, big);
                let op = match kind {
                    ShiftKind::Lsl => 0,
                    ShiftKind::Lsr => 1,
                    ShiftKind::Asr => 2,
                    ShiftKind::Asl { .. } => return None,
                };
                self.a.shiftv(false, op, r, x, nr);
                self.a.bind(join);
                let was = self.a.cold(true);
                self.a.bind(big);
                if op == 2 {
                    self.a.asr_imm(false, r, x, 31);
                } else {
                    self.a.mov_w(r, ZR);
                }
                self.a.b(join);
                self.a.cold(was);
                self.nz_v0(r, la, None);
                fin!(dst, r);
            }
            Plan::LShift16Imm { dst, a, n } => {
                let x = self.rd(a, LAZY)?;
                let r = self.alloc()?;
                if !(-15..=15).contains(&n) {
                    self.a.mov_w(r, ZR);
                } else if n >= 0 {
                    self.a.lsl_imm(false, r, x, n as u32);
                    self.a.ubfx(false, r, r, 0, 16);
                } else {
                    self.a.lsr_imm(false, r, x, (-n) as u32);
                }
                if la & (FN | FZ | FV) != 0 {
                    self.a.lsl_imm(false, T1, r, 16);
                    self.nz_v0(T1, la, None);
                }
                if deferred {
                    out.push((dst, r));
                } else {
                    self.wr(dst, r)?;
                }
            }
            Plan::Add16 {
                dst,
                a,
                b,
                sub,
                sat,
            } => {
                // Few scratch registers: it sits in bundles with two accesses.
                let x = self.rd(a, T0)?;
                let y = self.rd(b, T1)?;
                let r = self.alloc()?;
                self.a.lsl_imm(false, T0, x, 16);
                self.a.addsub_sh(false, sub, true, T0, T0, y, Sh::Lsl, 16);
                let cold = self.a.label();
                let back = self.a.label();
                self.a.set_tag(cat::FLAGS);
                self.a.bcond(Cond::Vs, cold);
                self.a.set_tag(cat::OP);
                self.a.bind(back);
                self.a.lsr_imm(false, r, T0, 16);
                let was = self.a.cold(true);
                self.a.bind(cold);
                if sat {
                    self.a.asr_imm(false, T0, T0, 31);
                    self.a.logic_imm(false, 2, T0, T0, 0x8000_0000);
                    self.a.logic_imm(false, 0, T0, T0, 0xffff_0000);
                    // `cold_nzcv` uses T0 and T1: N and Z from a copy.
                    self.a.mov_w(r, T0);
                    self.cold_nzcv(Some(r), true, None, true);
                    self.a.mov_w(T0, r);
                }
                self.set_vs();
                self.a.b(back);
                self.a.cold(was);
                if deferred {
                    out.push((dst, r));
                } else {
                    self.wr(dst, r)?;
                }
            }
            Plan::AddAc0 {
                dst,
                a,
                b,
                sub,
                sat,
            } => {
                let x = self.rd(a, LAZY)?;
                let y = self.rd(b, LAZY)?;
                let r = res!(dst);
                self.a.adcs_w(sub, r, x, y);
                let cold = self.a.label();
                let back = self.a.label();
                self.a.set_tag(cat::FLAGS);
                self.a.bcond(Cond::Vs, cold);
                self.a.set_tag(cat::OP);
                self.a.bind(back);
                let was = self.a.cold(true);
                self.a.bind(cold);
                if sat {
                    self.a.asr_imm(false, r, r, 31);
                    self.a.logic_imm(false, 2, r, r, 0x8000_0000);
                    self.cold_nzcv(Some(r), true, None, true);
                }
                self.set_vs();
                self.a.b(back);
                self.a.cold(was);
                fin!(dst, r);
            }
            Plan::Neg32 { dst, a, sat } => {
                let x = self.rd(a, LAZY)?;
                let r = res!(dst);
                let saved = if la & FC != 0 {
                    let s = self.alloc()?;
                    self.a.cset(s, Cond::Cs);
                    Some(s)
                } else {
                    None
                };
                self.a.negs_w(r, x);
                let cold = self.a.label();
                let back = self.a.label();
                self.a.bcond(Cond::Vs, cold);
                if saved.is_some() {
                    self.nz_v0(r, la, saved);
                }
                self.a.bind(back);
                let was = self.a.cold(true);
                self.a.bind(cold);
                if sat {
                    self.mov_k(r, 0x7fff_ffff);
                }
                self.cold_nzcv(Some(r), true, saved, true);
                self.set_vs();
                self.a.b(back);
                self.a.cold(was);
                fin!(dst, r);
            }
            Plan::MinMax32 { dst, a, b, max } => {
                let x = self.rd(a, LAZY)?;
                let y = self.rd(b, LAZY)?;
                let r = res!(dst);
                let saved = if la & FC != 0 {
                    let s = self.alloc()?;
                    self.a.cset(s, Cond::Cs);
                    Some(s)
                } else {
                    None
                };
                self.a.subs(false, ZR, x, y);
                self.a
                    .csel(false, r, x, y, if max { Cond::Gt } else { Cond::Lt });
                if la != 0 {
                    if la & (FN | FZ | FV) == 0 {
                        // Only C live: put it back.
                        if let Some(s) = saved {
                            self.a.subs_imm(false, ZR, s, 1);
                        }
                    } else {
                        self.nz_v0(r, la | FN, saved);
                    }
                }
                fin!(dst, r);
            }
            Plan::Abs32 { dst, a } => {
                let x = self.rd(a, LAZY)?;
                let r = res!(dst);
                let saved = if la & FC != 0 {
                    let s = self.alloc()?;
                    self.a.cset(s, Cond::Cs);
                    Some(s)
                } else {
                    None
                };
                self.a.subs_imm(false, ZR, x, 0);
                self.a.csel_op(false, 3, r, x, x, Cond::Ge);
                let cold = self.a.label();
                let back = self.a.label();
                self.a.tb(true, r, 31, cold);
                if la != 0 {
                    self.nz_v0(r, la | FN, saved);
                }
                self.a.bind(back);
                let was = self.a.cold(true);
                self.a.bind(cold);
                self.mov_k(r, 0x7fff_ffff);
                self.cold_nzcv(Some(r), true, saved, true);
                self.set_vs();
                self.a.b(back);
                self.a.cold(was);
                fin!(dst, r);
            }
            Plan::Abs16V { dst, a } => {
                // Both halves at once: x ^ s + (s & 1) per half with s its sign, which no half
                // carries out of (0 ^ 0 + 0, 0x8000 ^ 0xffff + 1).
                let x = self.rd(a, LAZY)?;
                self.a.lsr_imm(false, T0, x, 15);
                self.a.logic_imm(false, 0, T0, T0, 0x0001_0001);
                self.a.lsl_imm(false, T1, T0, 16);
                self.a.sub(false, T1, T1, T0);
                self.a.eor(false, T1, x, T1);
                let r = res!(dst);
                self.a.add(false, r, T1, T0);
                // A half still negative was 0x8000: to 0x7fff.
                let cold = self.a.label();
                let back = self.a.label();
                self.a.logic_imm(false, 0, T0, r, 0x8000_8000);
                self.a.cb(true, false, T0, cold);
                let flags = la & (FN | FZ | FV) != 0;
                if flags {
                    self.nz_halves(r, false, false);
                }
                self.a.bind(back);
                let was = self.a.cold(true);
                self.a.bind(cold);
                self.a.addsub_sh(false, true, false, r, r, T0, Sh::Lsr, 15);
                self.set_vs();
                if flags {
                    self.nz_halves(r, true, false);
                }
                self.a.b(back);
                self.a.cold(was);
                fin!(dst, r);
            }
            Plan::Neg16V { dst, a } => {
                let x = self.rd(a, LAZY)?;
                self.a.logic_imm(false, 0, T0, x, 0xffff_0000);
                self.a.neg_w(T0, T0);
                self.a.neg_w(T1, x);
                self.a.bfi(false, T0, T1, 0, 16);
                // Negative before and after: 0x8000, to 0x7fff.
                self.a.and(false, T1, x, T0);
                self.a.logic_imm(false, 0, T1, T1, 0x8000_8000);
                let r = res!(dst);
                self.a.mov_w(r, T0);
                let cold = self.a.label();
                let back = self.a.label();
                self.a.cb(true, false, T1, cold);
                if la != 0 {
                    self.nz_halves(r, false, true);
                }
                self.a.bind(back);
                let was = self.a.cold(true);
                self.a.bind(cold);
                self.a.addsub_sh(false, true, false, r, r, T1, Sh::Lsr, 15);
                self.set_vs();
                if la != 0 {
                    self.nz_halves(r, true, true);
                }
                self.a.b(back);
                self.a.cold(was);
                fin!(dst, r);
            }
            Plan::AddSub32Dual {
                sum,
                diff,
                a,
                b,
                sat,
            } => {
                let x = self.rd(a, LAZY)?;
                let y = self.rd(b, LAZY)?;
                let p = self.alloc()?;
                let m = self.alloc()?;
                let c = self.alloc()?;
                let cold = self.a.label();
                let back = self.a.label();
                self.a.adds(false, p, x, y);
                self.a.cset(c, Cond::Cs);
                self.a.bcond(Cond::Vs, cold);
                self.a.subs(false, m, x, y);
                self.a.bcond(Cond::Vs, cold);
                if la != 0 {
                    self.nz_words(p, m, c, false);
                }
                self.a.bind(back);
                let was = self.a.cold(true);
                self.a.bind(cold);
                for (r, minus) in [(p, false), (m, true)] {
                    self.a.addsub_sh(false, minus, true, r, x, y, Sh::Lsl, 0);
                    if sat {
                        let fine = self.a.label();
                        self.a.bcond(Cond::Vc, fine);
                        self.a.asr_imm(false, r, r, 31);
                        self.a.logic_imm(false, 2, r, r, 0x8000_0000);
                        self.a.bind(fine);
                    }
                }
                self.set_vs();
                if la != 0 {
                    self.nz_words(p, m, c, true);
                }
                self.a.b(back);
                self.a.cold(was);
                if deferred {
                    out.push((sum, p));
                    out.push((diff, m));
                } else {
                    self.wr(sum, p)?;
                    self.wr(diff, m)?;
                }
            }
            Plan::Mult32 { dst, a, b, mmod } if matches!(mmod, 1 | 3 | 9) => {
                let ro = |n: u8| Opnd::Reg(Loc::Off(rgo(offset_of!(Regs, r), n as usize)));
                let x = self.rd(ro(a), ZR)?;
                let y = self.rd(ro(b), ZR)?;
                let d = ro(dst);
                let r = res!(d);
                match mmod {
                    1 => {
                        // Fractional, truncated: (a * b << 1) >> 32, saturated (only
                        // 0x80000000 squared overflows).
                        self.a.mull(true, T0, x, y);
                        self.a.asr_imm(true, T0, T0, 31);
                        self.a.addsub_ext(true, false, T1, T0, T0, Ext::Sxtw, 0);
                        let cold = self.a.label();
                        let back = self.a.label();
                        self.a.cb(true, true, T1, cold);
                        self.a.mov_w(r, T0);
                        self.v0_keep(la);
                        self.a.bind(back);
                        let was = self.a.cold(true);
                        self.a.bind(cold);
                        self.mov_k(r, 0x7fff_ffff);
                        self.cold_nzcv(None, true, None, true);
                        self.set_vs();
                        self.a.b(back);
                        self.a.cold(was);
                    }
                    3 => {
                        self.a.mul(false, r, x, y);
                        self.v0_keep(la);
                    }
                    9 => {
                        // Mixed (signed by unsigned), fractional unshifted, truncated: the
                        // high word of the 64-bit product, which always fits.
                        self.a.sxtw(T0, x);
                        self.a.mov_w(T1, y);
                        self.a.mul(true, T0, T0, T1);
                        self.a.asr_imm(true, T0, T0, 32);
                        self.a.mov_w(r, T0);
                        self.v0_keep(la);
                    }
                    _ => return None,
                }
                fin!(d, r);
            }
            Plan::Mult32 { dst, a, b, mmod } => {
                // The other modes: the product extracted as the general 32 x 32 row does.
                let row = Row32 {
                    mmod: u32::from(mmod),
                    mm: true,
                    p: false,
                    op0: 3,
                    w0: true,
                    dst: usize::from(dst),
                    s0: usize::from(a),
                    s1: usize::from(b),
                };
                let w = self.row32(row, deferred, la)?;
                out.extend(w);
            }
            Plan::Mac { word, kind: 1 } if !mac_callout(&p) => {
                let w = self.mac16(word, deferred, la)?;
                out.extend(w);
            }
            Plan::Mac { word, kind: 2 } if !mac_callout(&p) && (word >> 19) & 1 == 0 => {
                let w = self.mult16_half(word, deferred, la)?;
                out.extend(w);
            }
            Plan::Mac { word, kind: 2 } if !mac_callout(&p) => {
                let w = self.mult16(word, deferred, la)?;
                out.extend(w);
            }
            Plan::Mac { word, kind: 3 } if !mac_callout(&p) => {
                let row = Row32 {
                    mmod: (word >> 21) & 15,
                    mm: (word >> 20) & 1 == 1,
                    p: (word >> 19) & 1 == 1,
                    op0: (word >> 11) & 3,
                    w0: (word >> 13) & 1 == 1,
                    dst: ((word >> 6) & 7) as usize,
                    s0: ((word >> 3) & 7) as usize,
                    s1: (word & 7) as usize,
                };
                let w = self.row32(row, deferred, la)?;
                out.extend(w);
            }
            // `RAISE n` (`h_sys`: the model line, ILAT); the block's end leaves only when an
            // event is pending.
            Plan::Raise { n } if !deferred && d_alone => {
                self.store_lc_if_spec();
                self.sys_call(super::super::helpers::SYS_RAISE, u32::from(n));
                if let Some(u) = self.spec {
                    self.a
                        .mem_imm(Mem::LdrW, LCREG, REGS, rgo(offset_of!(Regs, lc), u));
                }
            }
            Plan::Cli { dst } => {
                let im = off(offset_of!(Regs, imask));
                let r = res!(dst);
                self.a.mem_imm(Mem::LdrW, r, REGS, im);
                self.a.mem_imm(Mem::StrW, ZR, REGS, im);
                fin!(dst, r);
            }
            Plan::Sti { src } => {
                let v = self.rd(src, LAZY)?;
                self.a
                    .mem_imm(Mem::StrW, v, REGS, off(offset_of!(Regs, imask)));
            }
            Plan::Cache { ptr } => {
                if let Some(l) = ptr {
                    let o = Opnd::Reg(l);
                    let v = self.rd(o, LAZY)?;
                    let r = res!(o);
                    self.a.add_imm(false, r, v, 32);
                    fin!(o, r);
                }
            }
            Plan::AccZero { n } => {
                // `n` 2: `A1 = A0 = 0`, both.
                for k in [0u8, 1] {
                    if n == k || n == 2 {
                        self.a.mem_imm(Mem::StrX, ZR, REGS, acc_off(k));
                    }
                }
            }
            Plan::AccMov { dst, src } => {
                self.a.mem_imm(Mem::LdrX, T0, REGS, acc_off(src));
                self.a.mem_imm(Mem::StrX, T0, REGS, acc_off(dst));
            }
            Plan::AccSet { acc, src, signed } => {
                let v = self.rd(src, T0)?;
                if signed {
                    self.a.sbfx(true, T0, v, 0, 32);
                    self.a.ubfx(true, T0, T0, 0, 40);
                } else {
                    self.a.ubfx(true, T0, v, 0, 32);
                }
                self.a.mem_imm(Mem::StrX, T0, REGS, acc_off(acc));
            }
            Plan::AccShift { acc, n } => {
                // The image in T0, its bit 39 at bit 63 for the flags.
                let k = u32::from(n.unsigned_abs());
                self.a.mem_imm(Mem::LdrX, T0, REGS, acc_off(acc));
                if n >= 0 {
                    self.a.lsl_imm(true, T0, T0, k);
                    self.a.ubfx(true, T0, T0, 0, 40);
                } else {
                    self.a.ubfx(true, T0, T0, k, 40 - k);
                }
                self.a.mem_imm(Mem::StrX, T0, REGS, acc_off(acc));
                let av = if acc == 0 { B_AV0 } else { B_AV1 };
                self.a.logic_imm(true, 0, AST, AST, !(1u64 << av));
                if la & (FN | FZ) != 0 {
                    let t = self.alloc()?;
                    self.a.mrs_nzcv(t);
                    self.a.lsr_imm(true, T1, T0, 39);
                    self.a.bfi(true, t, T1, 31, 1);
                    self.a.clz(true, T1, T0);
                    self.a.lsr_imm(true, T1, T1, 6);
                    self.a.bfi(true, t, T1, 30, 1);
                    self.a.msr_nzcv(t);
                }
            }
            Plan::AccAdd => {
                // Both images with bit 39 at bit 63, so that the sum's own flags are the 40-bit
                // sum's: N, Z and C the guest's (but where it saturates), V the overflow.
                let live = la & (FN | FZ | FC | FV) != 0;
                let t = self.alloc()?;
                if live {
                    self.a.mrs_nzcv(t);
                }
                self.a.mem_imm(Mem::LdrX, T0, REGS, acc_off(0));
                self.a.mem_imm(Mem::LdrX, T1, REGS, acc_off(1));
                self.a.lsl_imm(true, T0, T0, 24);
                self.a.lsl_imm(true, T1, T1, 24);
                self.a.adds(true, T0, T0, T1);
                if live {
                    self.a.mrs_nzcv(T1);
                }
                let (cold, back) = (self.a.label(), self.a.label());
                self.a.bcond(Cond::Vs, cold);
                self.a.logic_imm(true, 0, AST, AST, !(1u64 << B_AV0));
                self.a.bind(back);
                self.a.lsr_imm(true, T0, T0, 24);
                self.a.mem_imm(Mem::StrX, T0, REGS, acc_off(0));
                if live {
                    self.a.lsr_imm(true, T1, T1, 29);
                    self.a.bfi(true, t, T1, 29, 3);
                    self.a.msr_nzcv(t);
                }
                let was = self.a.cold(true);
                self.a.bind(cold);
                // The sum's sign is the wrong one: the most positive value or the most negative.
                self.a.asr_imm(true, T0, T0, 63);
                self.a.logic_imm(true, 2, T0, T0, 1 << 63);
                if live {
                    self.a.logic_imm(true, 2, T1, T1, N_N);
                    self.a.logic_imm(true, 0, T1, T1, !N_Z);
                }
                self.a
                    .logic_imm(true, 1, AST, AST, 1 << B_AV0 | 1 << B_AV0S);
                self.a.b(back);
                self.a.cold(was);
            }
            Plan::AqFromCc { op } => {
                self.a.ubfx(true, T0, AST, B_CC, 1);
                if op != 0 {
                    self.a.ubfx(true, T1, AST, B_AQ, 1);
                    match op {
                        1 => self.a.orr(false, T0, T0, T1),
                        2 => self.a.and(false, T0, T0, T1),
                        _ => self.a.eor(false, T0, T0, T1),
                    }
                }
                self.a.bfi(true, AST, T0, B_AQ, 1);
            }
            Plan::RdCycles { dst, hi } => {
                // CYCLES after this instruction is counted (`Emitter::cyc_at`): `Regs` hold
                // CYCLES at the pinned code's entry, the dispatcher adds the executed count.
                let r = res!(dst);
                let field = if hi {
                    offset_of!(Regs, cycles2)
                } else {
                    offset_of!(Regs, cycles)
                } as u32;
                if self.b.flat {
                    self.a.mem_imm(Mem::LdrW, r, REGS, field);
                } else {
                    let t = self.alloc()?;
                    self.a.mem_imm(Mem::LdrX, T0, SP, Frame::CTX);
                    self.a
                        .mem_imm(Mem::LdrX, T1, T0, off(offset_of!(Ctx, run_budget)));
                    self.a.mem_imm(Mem::LdrX, t, SP, Frame::BADJ);
                    self.a.add(true, t, BUD, t);
                    let before = self.refund(self.i, true);
                    // `ctx.budget` before the instruction in `t`: the count run before it, plus
                    // the instruction itself (with the timed translator: cycles, the budget's
                    // whole units by an arithmetic shift, and the instruction's cost).
                    let own = match self.b.charge {
                        Some(c) => (c.upto(self.i + 1) - c.upto(self.i)) as i64,
                        None => 1,
                    };
                    if self.b.charge.is_some() {
                        // `T1` holds `run_budget`; `t + before` needs a temporary: `T1`'s
                        // whole units first.
                        let sh = UNIT.trailing_zeros();
                        self.a.asr_imm(true, T1, T1, sh);
                        self.add_any(t, t, before, T0);
                        self.a.asr_imm(true, t, t, sh);
                        self.a.mem_imm(Mem::LdrX, T0, SP, Frame::CTX);
                    } else {
                        self.a.add_k(true, t, t, before);
                    }
                    self.a.sub(true, T1, T1, t);
                    self.add_any(T1, T1, own, t);
                    self.a.mem_imm(Mem::LdrX, t, T0, off(offset_of!(Ctx, ccen)));
                    self.a.mul(true, T1, T1, t);
                    self.a
                        .mem_imm(Mem::LdrW, t, REGS, off(offset_of!(Regs, cycles)));
                    self.a
                        .mem_imm(Mem::LdrW, T0, REGS, off(offset_of!(Regs, cycles2)));
                    self.a.addsub_sh(true, false, false, t, t, T0, Sh::Lsl, 32);
                    self.a.add(true, t, t, T1);
                    if hi {
                        self.a.lsr_imm(true, t, t, 32);
                    }
                    self.a.mov_w(r, t);
                }
                fin!(dst, r);
            }
            Plan::AShift16Imm { dst, a, n, sat } => {
                // `shift::ashift16` for a constant `n` (`emit`'s form): AZ/AN of the 16-bit
                // result, V the overflow of a left shift (VS sticky), AC0 kept. Few scratch
                // registers: it sits in bundles with two accesses.
                let x = self.rd(a, LAZY)?;
                let own = x <= 4;
                let r = if n <= 0 && own { x } else { self.alloc()? };
                let ovf = if n > 0 { self.alloc()? } else { ZR };
                if n == 0 {
                    self.a.ubfx(false, r, x, 0, 16);
                } else if n < 0 {
                    self.a.sbfx(false, T0, x, 0, 16);
                    self.a.asr_imm(false, T0, T0, (-n).min(15) as u32);
                    self.a.ubfx(false, r, T0, 0, 16);
                } else {
                    self.a.sbfx(false, T0, x, 0, 16);
                    if n >= 16 {
                        // Every bit shifted out: overflow unless the value is 0.
                        self.a.clz(false, ovf, T0);
                        self.a.lsr_imm(false, ovf, ovf, 5);
                        self.a.logic_imm(false, 2, ovf, ovf, 1);
                        self.a.mov_w(r, ZR);
                    } else {
                        // The bits shifted out and the new sign: all equal, or overflow.
                        self.a.asr_imm(false, T0, T0, (15 - n) as u32);
                        self.a.add_imm(false, T0, T0, 1);
                        self.a.lsr_imm(false, ovf, T0, 1);
                        self.a.lsl_imm(false, r, x, n as u32);
                        self.a.ubfx(false, r, r, 0, 16);
                    }
                    if sat {
                        let fine = self.a.label();
                        self.a.cb(false, false, ovf, fine);
                        self.a.ubfx(false, T0, x, 15, 1);
                        self.mov_k(r, 0x7fff);
                        self.a.add(false, r, r, T0);
                        self.a.bind(fine);
                    }
                }
                if la & (FN | FZ | FV) != 0 {
                    self.a.lsl_imm(false, T1, r, 16);
                    self.nz_v0(T1, la, None);
                }
                if n > 0 {
                    let cold = self.a.label();
                    let back = self.a.label();
                    self.a.cb(true, false, ovf, cold);
                    self.a.bind(back);
                    let was = self.a.cold(true);
                    self.a.bind(cold);
                    self.a.lsl_imm(false, ovf, r, 16);
                    self.cold_nzcv(Some(ovf), true, None, true);
                    self.set_vs();
                    self.a.b(back);
                    self.a.cold(was);
                }
                if deferred {
                    out.push((dst, r));
                } else {
                    self.wr(dst, r)?;
                }
            }
            Plan::AShift16VImm { dst, a, n, .. } if n <= 0 => {
                let k = n.unsigned_abs();
                let x = self.rd(a, LAZY)?;
                self.a.sbfx(false, T1, x, k, 16 - k);
                self.a.asr_imm(false, T0, x, k);
                let r = res!(dst);
                self.a.bfi(false, T0, T1, 0, 16);
                self.a.mov_w(r, T0);
                if la & (FN | FZ | FV) != 0 {
                    self.nz_halves(r, false, false);
                }
                fin!(dst, r);
            }
            Plan::AShift16VImm { dst, a, n, sat } => {
                let x = self.rd(a, LAZY)?;
                // The saturation flag in x8's V bit, as in `mult16`.
                self.a.logic_imm(true, 0, AST, AST, !(1u64 << B_VSAT));
                // The low half first: `r` may be the register `x` is in.
                let r = res!(dst);
                for at in [0, 16] {
                    // 16 bits shifted by at most 15: nothing is lost in 32.
                    self.a.sbfx(false, T0, x, at, 16);
                    self.a.lsl_imm(false, T0, T0, n as u32);
                    self.a.sbfx(false, T1, T0, 0, 16);
                    self.a.sub(false, T1, T0, T1);
                    let cold = self.a.label();
                    let back = self.a.label();
                    self.a.cb(true, false, T1, cold);
                    self.a.bind(back);
                    self.a.bfi(false, r, T0, at, 16);
                    let was = self.a.cold(true);
                    self.a.bind(cold);
                    if sat {
                        self.a.asr_imm(false, T0, T0, 31);
                        self.a.logic_imm(false, 2, T0, T0, 0x7fff);
                    }
                    self.a.logic_imm(true, 1, AST, AST, 1u64 << B_VSAT);
                    self.a.b(back);
                    self.a.cold(was);
                }
                let cold = self.a.label();
                let back = self.a.label();
                self.a.tb(true, AST, B_VSAT, cold);
                let flags = la & (FN | FZ | FV) != 0;
                if flags {
                    self.nz_halves(r, false, false);
                }
                self.a.bind(back);
                let was = self.a.cold(true);
                self.a.bind(cold);
                self.set_vs();
                if flags {
                    self.nz_halves(r, true, false);
                }
                self.a.b(back);
                self.a.cold(was);
                fin!(dst, r);
            }
            Plan::AShift16By { dst, a, n, sat } => {
                // `shift::ashift16` by -32 to 31, in 64 bits: a left shift loses nothing there, so
                // it overflows where the low half does not hold it.
                let m = self.rd(n, T1)?;
                self.a.sbfx(false, T1, m, 0, 6);
                let x = self.rd(a, T0)?;
                self.a.sbfx(true, T0, x, 0, 16);
                let r = self.alloc()?;
                let ovf = self.alloc()?;
                let right = self.a.label();
                let done = self.a.label();
                self.a.tb(true, T1, 31, right);
                self.a.shiftv(true, 0, T0, T0, T1);
                self.a.sbfx(true, ovf, T0, 0, 16);
                self.a.sub(true, ovf, T0, ovf);
                self.a.b(done);
                self.a.bind(right);
                self.a.neg_w(T1, T1);
                self.a.shiftv(true, 2, T0, T0, T1);
                self.a.mov_x(ovf, ZR);
                self.a.bind(done);
                self.a.ubfx(false, r, T0, 0, 16);
                let cold = self.a.label();
                let back = self.a.label();
                self.a.cb(true, true, ovf, cold);
                if la & (FN | FZ | FV) != 0 {
                    self.a.lsl_imm(false, T1, r, 16);
                    self.nz_v0(T1, la, None);
                }
                self.a.bind(back);
                let was = self.a.cold(true);
                self.a.bind(cold);
                if sat {
                    self.a.asr_imm(true, T0, T0, 63);
                    self.mov_k(r, 0x7fff);
                    self.a.sub(false, r, r, T0);
                    self.a.ubfx(false, r, r, 0, 16);
                }
                self.a.lsl_imm(false, ovf, r, 16);
                self.cold_nzcv(Some(ovf), true, None, true);
                self.set_vs();
                self.a.b(back);
                self.a.cold(was);
                if deferred {
                    out.push((dst, r));
                } else {
                    self.wr(dst, r)?;
                }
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
                // `emit::add16_parts` per half, without host flags; `fl` collects V (bit 0,
                // either half), AC1 (bit 1, the high half's carry), AC0 (bit 2, the low half's).
                let x = self.rd(a, LAZY)?;
                let y = self.rd(b, LAZY)?;
                let rh = self.alloc()?;
                let rl = self.alloc()?;
                let fl = self.alloc()?;
                let t = self.alloc()?;
                self.a.mov_w(fl, ZR);
                for (r, high, sub, cbit) in [(rh, true, sub_hi, 1u32), (rl, false, sub_lo, 2)] {
                    let part = |e: &mut Self, d: R, s: R| {
                        if high {
                            e.a.lsr_imm(false, d, s, 16);
                        } else {
                            e.a.ubfx(false, d, s, 0, 16);
                        }
                    };
                    part(self, T0, x);
                    part(self, T1, y);
                    if sub {
                        self.a.sub(false, r, T0, T1);
                        self.a.lsr_imm(false, t, r, 31);
                        self.a.logic_imm(false, 2, t, t, 1);
                    } else {
                        self.a.add(false, r, T0, T1);
                        self.a.lsr_imm(false, t, r, 16);
                    }
                    self.a.logic_sh(false, 1, false, fl, fl, t, Sh::Lsl, cbit);
                    self.a.ubfx(false, r, r, 0, 16);
                    if sub {
                        self.a.eor(false, t, T0, T1);
                        self.a.eor(false, T1, T0, r);
                    } else {
                        self.a.eor(false, t, T0, r);
                        self.a.eor(false, T1, T1, r);
                    }
                    self.a.and(false, t, t, T1);
                    self.a.ubfx(false, t, t, 15, 1);
                    if sat {
                        let fine = self.a.label();
                        self.a.cb(false, false, t, fine);
                        self.a.ubfx(false, T0, T0, 15, 1);
                        self.mov_k(r, 0x7fff);
                        self.a.add(false, r, r, T0);
                        self.a.bind(fine);
                    }
                    self.a.orr(false, fl, fl, t);
                }
                // AC1 and VS live in x8.
                self.a.ubfx(false, T0, fl, 1, 1);
                self.a.bfi(true, AST, T0, 13, 1);
                self.a.ubfx(false, T0, fl, 0, 1);
                self.a.logic_sh(true, 1, false, AST, AST, T0, Sh::Lsl, B_VS);
                if la != 0 {
                    // N either half negative, Z either half zero, C the low half's carry, V.
                    self.a.set_tag(cat::FLAGS);
                    self.a.orr(false, T0, rh, rl);
                    self.a.lsr_imm(false, T0, T0, 15);
                    self.a.lsl_imm(false, T0, T0, 31);
                    self.a.clz(false, T1, rh);
                    self.a.clz(false, t, rl);
                    self.a.orr(false, T1, T1, t);
                    self.a.lsr_imm(false, T1, T1, 5);
                    self.a.bfi(false, T0, T1, 30, 1);
                    self.a.ubfx(false, T1, fl, 2, 1);
                    self.a.bfi(false, T0, T1, 29, 1);
                    self.a.bfi(false, T0, fl, 28, 1);
                    self.a.msr_nzcv(T0);
                    self.a.set_tag(cat::OP);
                }
                let (u, w) = if cross { (rl, rh) } else { (rh, rl) };
                let r = res!(dst);
                self.a.logic_sh(false, 1, false, r, w, u, Sh::Lsl, 16);
                fin!(dst, r);
            }
            Plan::MinMax16V { dst, a, b, max } => {
                // Per half, signed, without host flags: d = a - b fits in 17 bits, so
                // max = a - (d & (d >> 31)) and min = b + (d & (d >> 31)).
                let x = self.rd(a, LAZY)?;
                let y = self.rd(b, LAZY)?;
                let h = self.alloc()?;
                let l = self.alloc()?;
                for (out, lsb) in [(h, 16u32), (l, 0)] {
                    self.a.sbfx(false, T0, x, lsb, 16);
                    self.a.sbfx(false, T1, y, lsb, 16);
                    self.a.sub(false, out, T0, T1);
                    self.a.logic_sh(false, 0, false, out, out, out, Sh::Asr, 31);
                    if max {
                        self.a.sub(false, out, T0, out);
                    } else {
                        self.a.add(false, out, T1, out);
                    }
                }
                let r = res!(dst);
                self.a.ubfx(false, l, l, 0, 16);
                self.a.logic_sh(false, 1, false, r, l, h, Sh::Lsl, 16);
                if la & (FN | FZ | FV) != 0 {
                    self.nz_halves(r, false, false);
                }
                fin!(dst, r);
            }
            Plan::Extract {
                dst,
                a,
                pat,
                signed,
            } => {
                // `shift::extract`: bits 12:8 of the pattern the field's LSB, bits 4:0 its
                // length (shift counts taken modulo 32, as Cranelift's I32 shifts).
                let x = self.rd(a, LAZY)?;
                let p = self.rd(pat, LAZY)?;
                let m = self.alloc()?;
                self.a.ubfx(false, m, p, 8, 5);
                self.a.ubfx(false, T1, p, 0, 5);
                self.a.shiftv(false, 1, T0, x, m);
                self.a.mov_imm_w(m, 1);
                self.a.shiftv(false, 0, m, m, T1);
                self.a.sub_imm(false, m, m, 1);
                self.a.and(false, T0, T0, m);
                if signed {
                    self.a.mov_imm_w(m, 32);
                    self.a.sub(false, m, m, T1);
                    self.a.shiftv(false, 0, T0, T0, m);
                    self.a.shiftv(false, 2, T0, T0, m);
                }
                let r = res!(dst);
                self.a.mov_w(r, T0);
                if la != 0 {
                    // AZ, AN of the result; AC0 and V cleared: `tst`.
                    self.a.set_tag(cat::FLAGS);
                    self.a.tst(false, r, r);
                    self.a.set_tag(cat::OP);
                }
                fin!(dst, r);
            }
            Plan::ShiftBy {
                dst,
                a,
                n,
                arith,
                sat,
            } => {
                // `emit::shift_by`: the count is the low six bits of `n`, signed; left when
                // non-negative (an arithmetic left shift sets V when a bit unlike the sign is
                // lost, and saturates with `sat`), right when negative (arithmetic: at most
                // 31; logical: 32 gives 0).
                let x = self.rd(a, LAZY)?;
                let nv = self.rd(n, LAZY)?;
                let m = self.alloc()?;
                let ovf = self.alloc()?;
                let v = self.alloc()?;
                self.a.sbfx(false, m, nv, 0, 6);
                self.a.mov_w(ovf, ZR);
                let neg = self.a.label();
                let done = self.a.label();
                self.a.tb(true, m, 31, neg);
                if arith {
                    // The bits shifted out and the new sign: x >> (31 - m), all zeros or ones.
                    self.a.mov_imm_w(T1, 31);
                    self.a.sub(false, T1, T1, m);
                    self.a.shiftv(false, 2, T0, x, T1);
                    self.a.add_imm(false, T0, T0, 1);
                    self.a.lsr_imm(false, ovf, T0, 1);
                    if sat {
                        let fine = self.a.label();
                        self.a.cb(false, false, ovf, fine);
                        self.a.asr_imm(false, v, x, 31);
                        self.a.logic_imm(false, 2, v, v, 0x7fff_ffff);
                        self.a.b(done);
                        self.a.bind(fine);
                    }
                }
                self.a.shiftv(false, 0, v, x, m);
                self.a.b(done);
                self.a.bind(neg);
                self.a.neg_w(T1, m);
                if arith {
                    self.a.sxtw(T0, x);
                    self.a.shiftv(true, 2, T0, T0, T1);
                } else {
                    self.a.mov_w(T0, x);
                    self.a.shiftv(true, 1, T0, T0, T1);
                }
                self.a.mov_w(v, T0);
                self.a.bind(done);
                let r = res!(dst);
                if r != v {
                    self.a.mov_w(r, v);
                }
                self.nz_v0(r, la, None);
                if arith {
                    let cold = self.a.label();
                    let back = self.a.label();
                    self.a.cb(true, false, ovf, cold);
                    self.a.bind(back);
                    let was = self.a.cold(true);
                    self.a.bind(cold);
                    self.cold_nzcv(Some(r), true, None, true);
                    self.set_vs();
                    self.a.b(back);
                    self.a.cold(was);
                }
                fin!(dst, r);
            }
            Plan::Mac { word, kind } if mac_callout(&p) && !deferred && d_alone => {
                self.mac_call(self.stubs.p_mac, u64::from(word), u64::from(kind));
            }
            _ => return None,
        }
        Some(out)
    }

    fn cmp(&mut self, a: Opnd, b: Opnd, kind: CmpKind, flags: bool, la: u8) -> Option<()> {
        let x = self.rd(a, LAZY)?;
        let cond = match kind {
            CmpKind::Eq => Cond::Eq,
            CmpKind::Lt => Cond::Lt,
            CmpKind::Le => Cond::Le,
            CmpKind::LtU => Cond::Cc,
            CmpKind::LeU => Cond::Ls,
        };
        // The compare itself (a - b), into the host flags; a register operand loaded first.
        let mut y_reg = None;
        if !matches!(b, Opnd::Imm(k) if k < 4096 || (k.wrapping_neg() < 4096 && k != 0x8000_0000)) {
            y_reg = Some(self.rd(b, LAZY)?);
        }
        if !flags && la != 0 {
            // No guest flags: the host's must survive. Flag-free in 64 bits.
            let y = match y_reg {
                Some(y) => y,
                None => self.rd(b, LAZY)?,
            };
            match kind {
                CmpKind::Eq => {
                    self.a.sub(false, T0, x, y);
                    self.a.clz(false, T0, T0);
                    self.a.lsr_imm(false, T0, T0, 5);
                }
                CmpKind::Lt | CmpKind::Le => {
                    let (p, q) = if kind == CmpKind::Lt { (x, y) } else { (y, x) };
                    self.a.sxtw(T0, p);
                    self.a.addsub_ext(true, false, T0, T0, q, Ext::Sxtw, 0);
                    self.a.lsr_imm(true, T0, T0, 63);
                    if kind == CmpKind::Le {
                        self.a.logic_imm(false, 2, T0, T0, 1);
                    }
                }
                CmpKind::LtU | CmpKind::LeU => {
                    let (p, q) = if kind == CmpKind::LtU { (x, y) } else { (y, x) };
                    self.a.mov_w(T0, p);
                    self.a.addsub_ext(true, false, T0, T0, q, Ext::Uxtw, 0);
                    self.a.lsr_imm(true, T0, T0, 63);
                    if kind == CmpKind::LeU {
                        self.a.logic_imm(false, 2, T0, T0, 1);
                    }
                }
            }
            self.a.bfi(true, AST, T0, B_CC, 1);
            return Some(());
        }
        let old = self.a.set_tag(cat::FLAGS);
        let r = self.cmp_tail(x, b, y_reg, cond, flags, la, kind);
        self.a.set_tag(old);
        r
    }

    #[allow(clippy::too_many_arguments)]
    fn cmp_tail(
        &mut self,
        x: R,
        b: Opnd,
        mut y_reg: Option<R>,
        cond: Cond,
        flags: bool,
        la: u8,
        _kind: CmpKind,
    ) -> Option<()> {
        let cmp = |e: &mut Self, y_reg: &mut Option<R>| -> Option<()> {
            e.a.set_tag(cat::OP);
            match b {
                Opnd::Imm(k) if k < 4096 => e.a.subs_imm(false, ZR, x, k),
                Opnd::Imm(k) if k.wrapping_neg() < 4096 && k != 0x8000_0000 => {
                    e.a.adds_imm(false, ZR, x, k.wrapping_neg())
                }
                _ => {
                    let y = (*y_reg)?;
                    e.a.subs(false, ZR, x, y);
                }
            }
            e.a.set_tag(cat::FLAGS);
            Some(())
        };
        let _ = &mut y_reg;
        if flags && la & FV != 0 {
            // V is not the compare's: keep it.
            let c1 = self.a.label();
            let c2 = self.a.label();
            let j = self.a.label();
            self.a.bcond(Cond::Vs, c1);
            cmp(self, &mut y_reg)?;
            self.a.cset(T0, cond);
            self.a.bcond(Cond::Vs, c2);
            self.a.bind(j);
            self.a.bfi(true, AST, T0, B_CC, 1);
            let was = self.a.cold(true);
            self.a.bind(c1);
            cmp(self, &mut y_reg)?;
            self.a.cset(T0, cond);
            self.a.mrs_nzcv(T1);
            self.a.logic_imm(true, 1, T1, T1, N_V);
            self.a.msr_nzcv(T1);
            self.a.b(j);
            self.a.bind(c2);
            self.a.mrs_nzcv(T1);
            self.a.logic_imm(true, 0, T1, T1, !N_V);
            self.a.msr_nzcv(T1);
            self.a.b(j);
            self.a.cold(was);
            return Some(());
        }
        cmp(self, &mut y_reg)?;
        self.a.cset(T0, cond);
        self.a.bfi(true, AST, T0, B_CC, 1);
        Some(())
    }

    /// A 32 x 32 row (`apply_mac`'s `MacKind::Mult32`; `mac::mult32`, `mac::mac32`; PRM
    /// pp. 8-72 to 8-74 and 8-285 to 8-289): the product of the M32MMOD mode (p. 2-24: mixed
    /// signed by unsigned, unsigned, signed integer, or signed fractional shifted left by one);
    /// with `mm` the product alone, else the 72-bit pair `A1:0` (A1 its upper 40 bits, A0.W the
    /// lower 32) assigned, added or subtracted (`op0` 0 to 2) with 72-bit saturation (AV0,
    /// AV0S) or kept (3); then with `mm` or `w0` the value extracted to `dst` (`extract32_from72`)
    /// or to the pair `dst`/`dst + 1` with `p` (`extract64_from72`), V and VS of the
    /// saturation. AZ, AN and AC0 untouched. The 72-bit value lives as `hi:lo`, `lo` its low 32
    /// bits and `hi` the rest, signed (at most 41 bits), so no step needs host flags.
    fn row32(&mut self, r: Row32, deferred: bool, la: u8) -> Option<Vec<(Opnd, R)>> {
        use crate::interp::alu::{AV0, AV0S, RND_MOD};
        let ro = |n: usize| Opnd::Reg(Loc::Off(rgo(offset_of!(Regs, r), n)));
        let x = self.rd(ro(r.s0), ZR)?;
        let y = self.rd(ro(r.s1), ZR)?;
        let lo = self.alloc()?;
        let hi = self.alloc()?;
        let mixed = r.mmod & 8 != 0;
        let unsigned = r.mmod & 4 != 0;
        let integer = r.mmod & 2 != 0;
        let flag0 = r.mmod & 1 != 0;
        // The accumulator pair is a number of 0 to 2^72 - 1, not a signed one.
        let plain = unsigned && !mixed;
        // The product: its low 32 bits in T0 (zero-extended), the rest in T1 (signed).
        if r.mm || r.op0 != 3 {
            if mixed {
                self.a.sxtw(T0, x);
                self.a.mov_w(T1, y);
                self.a.mul(true, T0, T0, T1);
                self.a.asr_imm(true, T1, T0, 32);
            } else if unsigned {
                self.a.mull(false, T0, x, y);
                self.a.lsr_imm(true, T1, T0, 32);
            } else {
                self.a.mull(true, T0, x, y);
                if integer {
                    self.a.asr_imm(true, T1, T0, 32);
                } else {
                    // (a * b) << 1: the high part is the product shifted right by 31.
                    self.a.asr_imm(true, T1, T0, 31);
                    self.a.lsl_imm(true, T0, T0, 1);
                }
            }
            self.a.mov_w(T0, T0);
        }
        let (a0, a1) = (acc_off(0), acc_off(1));
        let load_acc = |e: &mut Self| {
            e.a.mem_imm(Mem::LdrW, lo, REGS, a0);
            e.a.mem_imm(Mem::LdrX, hi, REGS, a1);
            if plain {
                e.a.ubfx(true, hi, hi, 0, 40);
            } else {
                e.a.sbfx(true, hi, hi, 0, 40);
            }
        };
        if r.mm || r.op0 == 0 {
            self.a.mov_x(lo, T0);
            self.a.mov_x(hi, T1);
        } else {
            load_acc(self);
            if r.op0 != 3 {
                let sub = r.op0 == 2;
                self.a.addsub_sh(true, sub, false, lo, lo, T0, Sh::Lsl, 0);
                self.a.addsub_sh(true, sub, false, hi, hi, T1, Sh::Lsl, 0);
                // The carry or borrow out of the low 32 bits.
                let sh = if sub { Sh::Asr } else { Sh::Lsr };
                self.a.addsub_sh(true, false, false, hi, hi, lo, sh, 32);
                self.a.mov_w(lo, lo);
            }
        }
        if !r.mm && r.op0 != 3 {
            // 72-bit saturation (`accumulate72`): `hi` must fit 40 bits.
            if r.op0 != 0 {
                let (least, most) = if plain {
                    (0, (1u64 << 40) - 1)
                } else {
                    ((!0u64) << 39, (1u64 << 39) - 1)
                };
                let cold = self.a.label();
                let back = self.a.label();
                if plain {
                    self.a.ubfx(true, T0, hi, 0, 40);
                } else {
                    self.a.sbfx(true, T0, hi, 0, 40);
                }
                self.a.sub(true, T0, hi, T0);
                self.a.cb(true, true, T0, cold);
                self.a.logic_imm(true, 0, AST, AST, !u64::from(AV0));
                self.a.bind(back);
                let was = self.a.cold(true);
                self.a.bind(cold);
                let neg = self.a.label();
                let set = self.a.label();
                self.a.tb(true, hi, 63, neg);
                self.a.mov_imm_x(hi, most);
                self.a.mov_imm_x(lo, 0xffff_ffff);
                self.a.b(set);
                self.a.bind(neg);
                self.a.mov_imm_x(hi, least);
                self.a.mov_imm_x(lo, 0);
                self.a.bind(set);
                self.a.logic_imm(true, 1, AST, AST, u64::from(AV0 | AV0S));
                self.a.b(back);
                self.a.cold(was);
            } else {
                self.a.logic_imm(true, 0, AST, AST, !u64::from(AV0));
            }
            // `pair_to`: A0 = the low 32 bits (A0.X zero), A1 = the upper 40.
            self.a.mem_imm(Mem::StrX, lo, REGS, a0);
            self.a.ubfx(true, T0, hi, 0, 40);
            self.a.mem_imm(Mem::StrX, T0, REGS, a1);
        }
        let mut out = Vec::new();
        if !(r.mm || r.w0) {
            return Some(out);
        }
        // The extraction; the saturation flag in x8's V bit (as `mac16`).
        self.a.logic_imm(true, 0, AST, AST, !(1u64 << B_VSAT));
        let sat_unsigned = plain;
        // `cold` is entered with the value out of range; it sets the saturated value(s) from
        // the sign of `hi` and the flag.
        let saturate = |e: &mut Self, cold: Label, back: Label, vals: [(u64, u64); 2]| {
            let was = e.a.cold(true);
            e.a.bind(cold);
            let neg = e.a.label();
            let set = e.a.label();
            e.a.tb(true, hi, 63, neg);
            e.a.mov_imm_x(lo, vals[0].0);
            e.a.mov_imm_x(hi, vals[0].1);
            e.a.b(set);
            e.a.bind(neg);
            e.a.mov_imm_x(lo, vals[1].0);
            e.a.mov_imm_x(hi, vals[1].1);
            e.a.bind(set);
            e.a.logic_imm(true, 1, AST, AST, 1u64 << B_VSAT);
            e.a.b(back);
            e.a.cold(was);
        };
        if r.p {
            // `extract64_from72`: integer NS takes the low 64 bits; else saturation to 64
            // bits, unsigned or signed.
            if !(integer && flag0) {
                let cold = self.a.label();
                let back = self.a.label();
                if sat_unsigned {
                    self.a.lsr_imm(true, T1, hi, 32);
                } else {
                    self.a.addsub_ext(true, false, T1, hi, hi, Ext::Sxtw, 0);
                }
                self.a.cb(true, true, T1, cold);
                self.a.bind(back);
                let vals = if sat_unsigned {
                    [(0xffff_ffff, 0xffff_ffff), (0, 0)]
                } else {
                    [(0xffff_ffff, 0x7fff_ffff), (0, 0x8000_0000)]
                };
                saturate(self, cold, back, vals);
            }
        } else if integer && flag0 {
            // Integer NS: the low 32 bits.
        } else if integer {
            // Integer, saturated to 32 bits (unsigned: `satu32`; else `sat64` then `sat32`).
            let cold = self.a.label();
            let back = self.a.label();
            if sat_unsigned {
                self.a.mov_x(T1, hi);
            } else {
                self.a.sbfx(true, T1, lo, 31, 1);
                self.a.sub(true, T1, hi, T1);
            }
            self.a.cb(true, true, T1, cold);
            self.a.bind(back);
            let vals = if sat_unsigned {
                [(0xffff_ffff, 0), (0, 0)]
            } else {
                [(0x7fff_ffff, 0), (0x8000_0000, 0)]
            };
            saturate(self, cold, back, vals);
        } else {
            // Fractional: the upper part, rounded at bit 32 (`round_at`: plus half an LSB,
            // and with RND_MOD clear an exact half rounds to even) unless truncated; then
            // saturated to 32 bits.
            if flag0 {
                self.a.mov_x(T0, hi);
            } else {
                self.a
                    .addsub_sh(true, false, false, T0, hi, lo, Sh::Lsr, 31);
                let skip = self.a.label();
                self.a.tb(true, AST, RND_MOD.trailing_zeros(), skip);
                self.a.logic_imm(false, 2, T1, lo, 0x8000_0000);
                self.a.cb(true, false, T1, skip);
                self.a.logic_imm(true, 0, T0, T0, !1u64);
                self.a.bind(skip);
            }
            let cold = self.a.label();
            let back = self.a.label();
            if sat_unsigned {
                self.a.lsr_imm(true, T1, T0, 32);
            } else {
                self.a.addsub_ext(true, false, T1, T0, T0, Ext::Sxtw, 0);
            }
            self.a.cb(true, true, T1, cold);
            self.a.mov_w(lo, T0);
            self.a.bind(back);
            // Saturated from the sign of the rounded value.
            let was = self.a.cold(true);
            self.a.bind(cold);
            let neg = self.a.label();
            let set = self.a.label();
            self.a.tb(true, T0, 63, neg);
            self.a.mov_imm_x(
                lo,
                if sat_unsigned {
                    0xffff_ffff
                } else {
                    0x7fff_ffff
                },
            );
            self.a.b(set);
            self.a.bind(neg);
            self.a
                .mov_imm_x(lo, if sat_unsigned { 0 } else { 0x8000_0000 });
            self.a.bind(set);
            self.a.logic_imm(true, 1, AST, AST, 1u64 << B_VSAT);
            self.a.b(back);
            self.a.cold(was);
        }
        // V of the saturation (VS sticky).
        let cold = self.a.label();
        let back = self.a.label();
        self.a.tb(true, AST, B_VSAT, cold);
        self.v0_keep(la | FV);
        self.a.bind(back);
        let was = self.a.cold(true);
        self.a.bind(cold);
        self.cold_nzcv(None, true, None, true);
        self.set_vs();
        self.a.b(back);
        self.a.cold(was);
        let mut put = |e: &mut Self, n: usize, v: R| -> Option<()> {
            if deferred {
                out.push((ro(n), v));
                Some(())
            } else {
                e.wr(ro(n), v)
            }
        };
        put(self, r.dst, lo)?;
        if r.p {
            self.a.mov_w(hi, hi);
            put(self, r.dst + 1, hi)?;
        }
        Some(out)
    }

    /// A 16-bit multiply (`Mult16`, `apply_mac` with P set) in the default, FU or IS mode:
    /// unit 1 then unit 0, each `extract32(product16(..))`; V from the extraction (only the
    /// default mode's 0x8000 squared saturates). AZ/AN untouched.
    fn mult16(&mut self, w: u32, deferred: bool, la: u8) -> Option<Vec<(Opnd, R)>> {
        let mmod = (w >> 21) & 15;
        let w1 = (w >> 18) & 1 != 0;
        let h01 = (w >> 15) & 1;
        let h11 = (w >> 14) & 1;
        let w0 = (w >> 13) & 1 != 0;
        let h00 = (w >> 10) & 1;
        let h10 = (w >> 9) & 1;
        let dst = ((w >> 6) & 7) as usize;
        let ro = |n: usize| Opnd::Reg(Loc::Off(rgo(offset_of!(Regs, r), n)));
        let src0 = self.rd(ro(((w >> 3) & 7) as usize), ZR)?;
        let src1 = self.rd(ro((w & 7) as usize), ZR)?;
        let unsigned = mmod == 4;
        let mut out = Vec::new();
        // The saturation flag in x8's V bit (stale while translated code runs: the exit thunk
        // and `[--SP] = ASTAT` take V from NZCV), so that no scratch register holds it.
        let flag = if mmod == 0 {
            self.a.logic_imm(true, 0, AST, AST, !(1u64 << B_VSAT));
            Some(())
        } else {
            None
        };
        for (on, ha, hb, dreg) in [(w1, h01, h11, dst + 1), (w0, h00, h10, dst)] {
            if !on {
                continue;
            }
            let r = self.alloc()?;
            if unsigned {
                self.a.ubfx(false, T0, src0, 16 * ha, 16);
                self.a.ubfx(false, T1, src1, 16 * hb, 16);
            } else {
                self.a.sbfx(false, T0, src0, 16 * ha, 16);
                self.a.sbfx(false, T1, src1, 16 * hb, 16);
            }
            self.a.mul(false, r, T0, T1);
            if mmod == 0 {
                // (a * b) << 1: only 0x8000 * 0x8000 (2^30 << 1) leaves the 32-bit range.
                let cold = self.a.label();
                let back = self.a.label();
                self.a.mov_imm_w(T0, 0x4000_0000);
                self.a.sub(false, T0, r, T0);
                self.a.cb(false, false, T0, cold);
                self.a.lsl_imm(false, r, r, 1);
                self.a.bind(back);
                let was = self.a.cold(true);
                self.a.bind(cold);
                self.mov_k(r, 0x7fff_ffff);
                debug_assert!(flag.is_some());
                self.a.logic_imm(true, 1, AST, AST, 1u64 << B_VSAT);
                self.a.b(back);
                self.a.cold(was);
            }
            // Unit 1's result waits for the instruction's end when unit 0 still reads that
            // register (a source); otherwise, and for unit 0, it is written at once.
            let srcs = [((w >> 3) & 7) as usize, (w & 7) as usize];
            if deferred || (dreg == dst + 1 && w0 && srcs.contains(&dreg)) {
                out.push((ro(dreg), r));
            } else {
                self.wr(ro(dreg), r)?;
            }
        }
        match flag {
            Some(()) => {
                let cold = self.a.label();
                let back = self.a.label();
                self.a.tb(true, AST, B_VSAT, cold);
                self.v0_keep(la | FV);
                self.a.bind(back);
                let was = self.a.cold(true);
                self.a.bind(cold);
                self.cold_nzcv(None, true, None, true);
                self.set_vs();
                self.a.b(back);
                self.a.cold(was);
            }
            None => self.v0_keep(la),
        }
        Some(out)
    }

    /// A 16-bit multiply with its results in the halves of `dst` (`Mult16`, `apply_mac` with P
    /// clear), in the default mode (rounded at bit 16 of the doubled product: to even at the exact
    /// middle unless RND_MOD) or T (truncated): only 0x8000 squared saturates. AZ/AN untouched.
    fn mult16_half(&mut self, w: u32, deferred: bool, la: u8) -> Option<Vec<(Opnd, R)>> {
        use crate::interp::alu::RND_MOD;
        let round = (w >> 21) & 15 == 0;
        let on1 = (w >> 18) & 1 != 0;
        let on0 = (w >> 13) & 1 != 0;
        let ro = |n: u32| Loc::Off(rgo(offset_of!(Regs, r), (n & 7) as usize));
        let dst = ro(w >> 6);
        let src0 = self.rd(Opnd::Reg(ro(w >> 3)), ZR)?;
        let src1 = self.rd(Opnd::Reg(ro(w)), ZR)?;
        // The saturation flag in x8's V bit, as in `mult16`.
        self.a.logic_imm(true, 0, AST, AST, !(1u64 << B_VSAT));
        let mut out = Vec::new();
        for (on, ha, hb, half) in [
            (on1, (w >> 15) & 1, (w >> 14) & 1, Opnd::Hi(dst)),
            (on0, (w >> 10) & 1, (w >> 9) & 1, Opnd::Lo(dst)),
        ] {
            if !on {
                continue;
            }
            let r = self.alloc()?;
            self.a.sbfx(false, T0, src0, 16 * ha, 16);
            self.a.sbfx(false, T1, src1, 16 * hb, 16);
            self.a.mul(false, r, T0, T1);
            if round {
                let tie = self.a.label();
                let back = self.a.label();
                // 0x4000 each: the half that rounds, and the exact middle.
                self.a.ubfx(false, T1, r, 0, 15);
                self.a.add_imm12(false, r, r, 4);
                self.a.asr_imm(false, r, r, 15);
                self.a.sub_imm12(false, T1, T1, 4);
                self.a.cb(false, false, T1, tie);
                self.a.bind(back);
                let was = self.a.cold(true);
                self.a.bind(tie);
                self.a.tb(true, AST, RND_MOD.trailing_zeros(), back);
                self.a.logic_imm(false, 0, r, r, 0xffff_fffe);
                self.a.b(back);
                self.a.cold(was);
            } else {
                self.a.asr_imm(false, r, r, 15);
            }
            let cold = self.a.label();
            let back = self.a.label();
            self.a.logic_imm(false, 2, T0, r, 0x8000);
            self.a.cb(false, false, T0, cold);
            self.a.bind(back);
            let was = self.a.cold(true);
            self.a.bind(cold);
            self.mov_k(r, 0x7fff);
            self.a.logic_imm(true, 1, AST, AST, 1u64 << B_VSAT);
            self.a.b(back);
            self.a.cold(was);
            out.push((half, r));
        }
        let cold = self.a.label();
        let back = self.a.label();
        self.a.tb(true, AST, B_VSAT, cold);
        self.v0_keep(la | FV);
        self.a.bind(back);
        let was = self.a.cold(true);
        self.a.bind(cold);
        self.cold_nzcv(None, true, None, true);
        self.set_vs();
        self.a.b(back);
        self.a.cold(was);
        // Written after both units have read the sources, one of which may be `dst`.
        if !deferred {
            for (o, r) in out.drain(..) {
                self.wr(o, r)?;
            }
        }
        Some(out)
    }

    /// The 16-bit MAC of [`mac16_ok`] (`apply_mac`'s `Trad` rows with P set or no register
    /// written, the default mode): unit 1 then unit 0, each `acc op= (a.h * b.h) << 1`
    /// saturated to 40 bits (AVn, AVnS), the result of a writing unit extracted to a register
    /// saturated to 32 bits (V, VS); with no unit writing, V is left as it was.
    fn mac16(&mut self, w: u32, deferred: bool, la: u8) -> Option<Vec<(Opnd, R)>> {
        let w1 = (w >> 18) & 1 != 0;
        let op1 = (w >> 16) & 3;
        let h01 = (w >> 15) & 1;
        let h11 = (w >> 14) & 1;
        let w0 = (w >> 13) & 1 != 0;
        let op0 = (w >> 11) & 3;
        let h00 = (w >> 10) & 1;
        let h10 = (w >> 9) & 1;
        let dst = ((w >> 6) & 7) as usize;
        let s0 = ((w >> 3) & 7) as usize;
        let s1 = (w & 7) as usize;
        let ro = |n: usize| Opnd::Reg(Loc::Off(rgo(offset_of!(Regs, r), n)));
        let src0 = self.rd(ro(s0), ZR)?;
        let src1 = self.rd(ro(s1), ZR)?;
        // The extraction's saturation flag in x8's V bit, as in `mult16`.
        self.a.logic_imm(true, 0, AST, AST, !(1u64 << B_VSAT));
        let mut out = Vec::new();
        let units = [
            (1usize, op1, h01, h11, w1, dst + 1),
            (0, op0, h00, h10, w0, dst),
        ];
        for (u, op, ha, hb, wr, dreg) in units {
            if op == 3 && !wr {
                continue;
            }
            let acc = self.alloc()?;
            let accoff = if u == 0 {
                offset_of!(Regs, a0)
            } else {
                offset_of!(Regs, a1)
            } as u32;
            self.a.mem_imm(Mem::LdrX, acc, REGS, accoff);
            self.a.sbfx(true, acc, acc, 0, 40);
            if op != 3 {
                self.a.sbfx(false, T0, src0, 16 * ha, 16);
                self.a.sbfx(false, T1, src1, 16 * hb, 16);
                self.a.mul(false, T0, T0, T1);
                // (product << 1) sign-extended to 64 bits.
                self.a.sxtw(T0, T0);
                self.a.lsl_imm(true, T0, T0, 1);
                match op {
                    0 => self.a.mov_x(acc, T0),
                    1 => self.a.add(true, acc, acc, T0),
                    _ => self.a.sub(true, acc, acc, T0),
                }
                // 40-bit saturation.
                let cold = self.a.label();
                let back = self.a.label();
                self.a.sbfx(true, T0, acc, 0, 40);
                self.a.sub(true, T0, acc, T0);
                self.a.cb(true, true, T0, cold);
                let (av, avs) = if u == 0 {
                    (B_AV0, B_AV0S)
                } else {
                    (B_AV1, B_AV1S)
                };
                self.a.logic_imm(true, 0, AST, AST, !(1u64 << av));
                self.a.bind(back);
                let was = self.a.cold(true);
                self.a.bind(cold);
                // Saturate to the sign: 2^39 - 1 or -2^39.
                let neg = self.a.label();
                let set = self.a.label();
                self.a.tb(true, acc, 63, neg);
                self.a.mov_imm_x(acc, (1u64 << 39) - 1);
                self.a.b(set);
                self.a.bind(neg);
                self.a.mov_imm_x(acc, (!0u64) << 39);
                self.a.bind(set);
                self.a.logic_imm(true, 1, AST, AST, 1u64 << av);
                self.a.logic_imm(true, 1, AST, AST, 1u64 << avs);
                self.a.b(back);
                self.a.cold(was);
                self.a.ubfx(true, T0, acc, 0, 40);
                self.a.mem_imm(Mem::StrX, T0, REGS, accoff);
            }
            if wr {
                // extract32: saturate to 32 bits.
                let cold = self.a.label();
                let back = self.a.label();
                // acc - sext(acc.w): zero when it fits.
                self.a.addsub_ext(true, false, T0, acc, acc, Ext::Sxtw, 0);
                self.a.cb(true, true, T0, cold);
                self.a.bind(back);
                let was = self.a.cold(true);
                self.a.bind(cold);
                let neg = self.a.label();
                let set = self.a.label();
                self.a.tb(true, acc, 63, neg);
                self.a.mov_imm_x(acc, 0x7fff_ffff);
                self.a.b(set);
                self.a.bind(neg);
                self.mov_k(acc, 0x8000_0000);
                self.a.bind(set);
                self.a.logic_imm(true, 1, AST, AST, 1u64 << B_VSAT);
                self.a.b(back);
                self.a.cold(was);
                let d = ro(dreg);
                // Unit 1's result waits for the instruction's end when unit 0 still reads that
                // register (a source); otherwise it is written at once.
                let later = u == 1 && op0 != 3 && (dreg == s0 || dreg == s1);
                if deferred || later || pinned(rgo(offset_of!(Regs, r), dreg)).is_none() {
                    out.push((d, acc));
                } else {
                    self.wr(d, acc)?;
                }
            }
        }
        if w0 || w1 {
            // V of the extraction (VS sticky); AZ/AN untouched (a MAC, not a move).
            let cold = self.a.label();
            let back = self.a.label();
            self.a.tb(true, AST, B_VSAT, cold);
            self.v0_keep(la | FV);
            self.a.bind(back);
            let was = self.a.cold(true);
            self.a.bind(cold);
            self.cold_nzcv(None, true, None, true);
            self.set_vs();
            self.a.b(back);
            self.a.cold(was);
        }
        Some(out)
    }
}

/// The fields of a 32 x 32 row ([`E::row32`]).
#[derive(Clone, Copy)]
struct Row32 {
    mmod: u32,
    mm: bool,
    p: bool,
    op0: u32,
    w0: bool,
    dst: usize,
    s0: usize,
    s1: usize,
}

/// Registers read and written by a slot-0 plan (for the bundle scheduler).
fn op_sets(p: &Plan) -> Option<(u64, u64)> {
    let r = |o: Opnd| opnd_reads(o);
    let w = |o: Opnd| opnd_writes(o);
    let rr = |n: u8| rid(rgo(offset_of!(Regs, r), n as usize));
    Some(match *p {
        Plan::Nop
        | Plan::CcNot
        | Plan::CcStat { .. }
        | Plan::AqFromCc { .. }
        | Plan::Raise { .. } => (0, 0),
        Plan::AccZero { n: 2 } => (0, rid(acc_off(0)) | rid(acc_off(1))),
        Plan::AccZero { n } => (0, rid(acc_off(n))),
        Plan::AccMov { dst, src } => (rid(acc_off(src)), rid(acc_off(dst))),
        Plan::AccSet { acc, src, .. } => (r(src)?, rid(acc_off(acc))),
        Plan::AccShift { acc, .. } => (rid(acc_off(acc)), rid(acc_off(acc))),
        Plan::AccAdd => (rid(acc_off(0)) | rid(acc_off(1)), rid(acc_off(0))),
        Plan::RdCycles { dst, .. } => (half_reads(dst)?, w(dst)?),
        Plan::MinMax16V { dst, a, b, .. } | Plan::AddSubVec16 { dst, a, b, .. } => {
            (r(a)? | r(b)? | half_reads(dst)?, w(dst)?)
        }
        Plan::AShift16Imm { dst, a, .. } => (r(a)? | half_reads(dst)?, w(dst)?),
        Plan::AShift16VImm { dst, a, .. } => (r(a)?, w(dst)?),
        Plan::AShift16By { dst, a, n, .. } => (r(a)? | r(n)? | half_reads(dst)?, w(dst)?),
        Plan::AddSub32Dual {
            sum, diff, a, b, ..
        } => (r(a)? | r(b)?, w(sum)? | w(diff)?),
        Plan::Extract { dst, a, pat, .. } => (r(a)? | r(pat)? | half_reads(dst)?, w(dst)?),
        Plan::ShiftBy { dst, a, n, .. } => (r(a)? | r(n)? | half_reads(dst)?, w(dst)?),
        Plan::Cli { dst } => (half_reads(dst)?, w(dst)?),
        Plan::Cache { ptr: Some(l) } => (loc_id(l), loc_id(l)),
        Plan::Cache { ptr: None } => (0, 0),
        Plan::Sti { src } => (r(src)?, 0),
        Plan::Mov { dst, src } => (r(src)? | half_reads(dst)?, w(dst)?),
        Plan::MovCond { dst, src, .. } => (r(src)? | r(dst)?, w(dst)?),
        Plan::Alu32 { dst, a, b, .. }
        | Plan::AddAc0 { dst, a, b, .. }
        | Plan::MinMax32 { dst, a, b, .. }
        | Plan::PtrAdd { dst, a, b, .. }
        | Plan::PtrAddShifted { dst, a, b, .. }
        | Plan::PtrSub { dst, a, b }
        | Plan::Mul { dst, a, b }
        | Plan::Pack { dst, a, b }
        | Plan::Add16 { dst, a, b, .. } => (r(a)? | r(b)? | half_reads(dst)?, w(dst)?),
        Plan::Not32 { dst, a }
        | Plan::Neg32 { dst, a, .. }
        | Plan::Abs32 { dst, a }
        | Plan::Abs16V { dst, a }
        | Plan::Neg16V { dst, a }
        | Plan::PtrShift { dst, a, .. }
        | Plan::ShiftImm { dst, a, .. }
        | Plan::LShift16Imm { dst, a, .. }
        | Plan::SignBits { dst, a, .. }
        | Plan::Rot32 { dst, a, .. } => (r(a)? | half_reads(dst)?, w(dst)?),
        Plan::Ext { dst, src, .. } => (r(src)? | half_reads(dst)?, w(dst)?),
        Plan::BitMod { dst, a, .. } => (r(a)? | half_reads(dst)?, w(dst)?),
        Plan::ShiftReg { dst, m, .. } => (r(dst)? | r(m)?, w(dst)?),
        Plan::BitTst { a, .. } => (r(a)?, 0),
        Plan::Cmp { a, b, .. } => (r(a)? | r(b)?, 0),
        Plan::CcToReg { dst, .. } => (half_reads(dst)?, w(dst)?),
        Plan::CcFromReg { src } => (r(src)?, 0),
        Plan::Mult32 { dst, a, b, .. } => (rr(a) | rr(b), rr(dst)),
        Plan::Mac { word, kind: 3 } => {
            let s0 = ((word >> 3) & 7) as u8;
            let s1 = (word & 7) as u8;
            let d = ((word >> 6) & 7) as u8;
            (rr(s0) | rr(s1), rr(d) | rr(d + 1))
        }
        Plan::Mac { word, .. } => {
            let s0 = ((word >> 3) & 7) as u8;
            let s1 = (word & 7) as u8;
            let d = ((word >> 6) & 7) as u8;
            if mac16_writes(word) && (word >> 19) & 1 == 0 {
                // Halves of `d`, whose other half stays.
                return Some((rr(s0) | rr(s1) | rr(d), rr(d)));
            }
            let mut wr = 0;
            if (word >> 18) & 1 != 0 {
                wr |= rr(d + 1);
            }
            if (word >> 13) & 1 != 0 {
                wr |= rr(d);
            }
            (rr(s0) | rr(s1), wr)
        }
        _ => return None,
    })
}

/// A half destination's register is read too (the other half kept).
fn half_reads(o: Opnd) -> Option<u64> {
    Some(match o {
        Opnd::Lo(l) | Opnd::Hi(l) => rid(loc_off(l)?),
        _ => 0,
    })
}

/// The registers a post-modify reads and writes, `None` inside when the form is not taken,
/// `Some(None)` when there is no update.
fn post_sets(a: AddrPlan) -> Option<Option<(u64, u64)>> {
    let AddrPlan::Post(ptr, post) = a else {
        return Some(None);
    };
    let p = rid(loc_off(ptr)?);
    let mut r = p;
    match post {
        Post::Plain(..) => {}
        Post::PlainReg(_, m) => r |= rid(loc_off(m)?),
        Post::Dag(n, _) => {
            r |= rid(rgo(offset_of!(Regs, l), n)) | rid(rgo(offset_of!(Regs, b), n));
        }
        Post::DagReg(n, m) => {
            r |= rid(loc_off(m)?)
                | rid(rgo(offset_of!(Regs, l), n))
                | rid(rgo(offset_of!(Regs, b), n));
        }
    }
    Some(Some((r, p)))
}

/// Whether the specialised self-loop may be emitted: no instruction writes a loop register.
fn spec_ok(b: &BlockIn) -> bool {
    use crate::decode::Reg::*;
    let regs = [Lc0, Lc1, Lt0, Lt1, Lb0, Lb1];
    b.insns.iter().all(|d| {
        d.insn
            .slots()
            .iter()
            .all(|s| regs.iter().all(|r| !s.writes.contains(*r)))
    })
}
