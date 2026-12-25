//! The functions translated code calls: memory access through the interpreter's `load` and
//! `store` (bus, CPLBs, core MMRs, hooks), the slow path through its `exec_insn`, and the DAG
//! circular modify. They are `extern "C"` and take the run context by raw pointer.
//!
//! Safety: every helper is called only from translated code that `Translator::run` entered
//! with a `Ctx` whose `tr` and `bus` pointers were made from the `&mut Translator` and the
//! `&mut dyn Bus` of that call and stay valid until it returns; the dispatcher holds no Rust
//! reference into the translator while translated code runs (`docs/translator.md`, "Unsafe").

use cpu_api::{HaltReason, Regs, Width};

use super::ctx::{Ctx, ST_BRANCH, ST_EXC, ST_EXIT, ST_HALT, ST_IDLE, ST_OK};
use crate::interp::{Ctl, Interp};

/// A data load: `(status << 32) | value`.
///
/// # Safety
/// See the module comment: `ctx` must be the live context of the current `run`.
#[allow(unsafe_code)]
pub unsafe extern "C" fn h_load(ctx: *mut Ctx, pc: u32, addr: u32, width: u32) -> i64 {
    // SAFETY: the dispatcher built `ctx` from live `&mut` borrows for the duration of this
    // translated-code entry and touches neither while the code runs.
    let (tr, bus) = unsafe { ((*ctx).tr.as_mut().unwrap(), &mut *(*ctx).bus) };
    // SAFETY: as above; `run_n`, `run_budget` and `budget` (stored by translated code before
    // the call) are plain fields of the live context.
    tr.interp.progress = unsafe { (*ctx).progress() };
    // SAFETY: as above.
    tr.interp.timed_own = unsafe { (*ctx).own };
    tr.stats.mem_calls[0] += 1;
    let w = Width::from_bytes(width as u8).unwrap_or(Width::B4);
    let mark = tr.mmr_mark();
    let r = tr.interp.load(bus, pc, addr, w);
    // SAFETY: as above.
    unsafe { tr.drain_timed(ctx) };
    match r {
        Ok(v) => {
            let st = if !tr.interp.flat && Interp::is_mmr(addr) {
                tr.mmr_status(bus, pc, mark)
            } else {
                tr.map_fill(addr, false);
                ST_OK
            };
            (st << 32) | i64::from(v as u32)
        }
        Err(e) => {
            tr.exc = Some(e);
            ST_EXC << 32
        }
    }
}

/// A data store: the status. A store into translated code invalidates it and asks for an exit
/// after the instruction, so the bytes the next instruction executes are the new ones.
///
/// # Safety
/// As [`h_load`].
#[allow(unsafe_code)]
pub unsafe extern "C" fn h_store(ctx: *mut Ctx, pc: u32, addr: u32, width: u32, value: u32) -> i64 {
    // SAFETY: as in `h_load`.
    let (tr, bus) = unsafe { ((*ctx).tr.as_mut().unwrap(), &mut *(*ctx).bus) };
    // SAFETY: as above; `run_n`, `run_budget` and `budget` (stored by translated code before
    // the call) are plain fields of the live context.
    tr.interp.progress = unsafe { (*ctx).progress() };
    // SAFETY: as above.
    tr.interp.timed_own = unsafe { (*ctx).own };
    tr.stats.mem_calls[1] += 1;
    let w = Width::from_bytes(width as u8).unwrap_or(Width::B4);
    let mark = tr.mmr_mark();
    // Checked below (`code_written`), so the bus need not record it for `invalidate`.
    let r = tr.interp.store_as(bus, pc, addr, w, u64::from(value), true);
    // SAFETY: as above.
    unsafe { tr.drain_timed(ctx) };
    match r {
        Ok(()) => {
            let mut st = if !tr.interp.flat && Interp::is_mmr(addr) {
                // A CPLB register write forgets the map's grants before the next access.
                let maps = tr.map_resync();
                // SAFETY: as in `h_slow`; the table of the mode in force (a store does not
                // change the mode, so this is the pointer already there).
                unsafe { ((*ctx).map, (*ctx).pin_map) = maps };
                tr.mmr_status(bus, pc, mark)
            } else {
                ST_OK
            };
            if tr.code_written(addr, width) {
                st |= ST_EXIT;
            } else if st == ST_OK {
                tr.map_fill(addr, true);
            }
            st
        }
        Err(e) => {
            tr.exc = Some(e);
            ST_EXC
        }
    }
}

/// The slow path: instruction `idx` of block `block` through the interpreter's `exec_insn`.
///
/// # Safety
/// As [`h_load`].
#[allow(unsafe_code)]
pub unsafe extern "C" fn h_slow(ctx: *mut Ctx, block: u64, idx: u32) -> i64 {
    // SAFETY: as in `h_load`.
    let (tr, bus) = unsafe { ((*ctx).tr.as_mut().unwrap(), &mut *(*ctx).bus) };
    // SAFETY: as above; `run_n`, `run_budget` and `budget` (stored by translated code before
    // the call) are plain fields of the live context.
    tr.interp.progress = unsafe { (*ctx).progress() };
    // Borrowed, not copied: an `Insn` is several hundred bytes and the slow path is hot.
    let d = &tr.blocks[block as usize]
        .as_ref()
        .expect("slow path of a live block")
        .insns[idx as usize];
    tr.stats.slow_calls += 1;
    tr.interp.timed_own = tr.blocks[block as usize]
        .as_ref()
        .and_then(|b| b.charge.as_deref())
        .map_or(0, |t| t.upto(idx as usize + 1) - t.upto(idx as usize));
    if let Some(h) = tr.slow_ops.as_mut() {
        *h.entry(super::SlowKey::of(&d.insn)).or_insert(0) += 1;
    }
    // An MMR access inside the slow path ends the block after the instruction, as `h_load`
    // and `h_store` do: it is a stop point of the turn-end rule, so the dispatcher must see
    // it right after the instruction that made it.
    let mark = tr.mmr_mark();
    let before = std::mem::take(&mut tr.interp.turn_end);
    let pc = d.pc;
    let r = tr.interp.exec_insn(bus, d.pc, d.next, &d.insn);
    // SAFETY: as above.
    unsafe { tr.drain_timed(ctx) };
    let mmr = tr.interp.turn_end;
    tr.interp.turn_end |= before;
    // The instruction may have written a CPLB register or SYSCFG (the mode).
    let maps = tr.map_resync();
    // SAFETY: `ctx` is live (as above); `tr` does not reach the `Ctx` (the dispatcher's
    // `Box<Ctx>` is not touched through it here), so this write aliases no reference.
    unsafe { ((*ctx).map, (*ctx).pin_map) = maps };
    match r {
        Ok(Ctl::Fall) if mmr => tr.mmr_status(bus, pc, mark),
        Ok(Ctl::Fall) => ST_OK,
        Ok(Ctl::Branch(t)) => {
            tr.interp.regs.pc = t;
            ST_BRANCH
        }
        // The flat-memory mode (oracle fixtures) completes IDLE and EMUEXCPT as no-ops.
        Ok(Ctl::Idle) if tr.interp.flat => ST_OK,
        Ok(Ctl::Halt(HaltReason::Emulation)) if tr.interp.flat => ST_OK,
        Ok(Ctl::Idle) => ST_IDLE,
        Ok(Ctl::Halt(r)) => {
            tr.halt = Some(r);
            ST_HALT
        }
        Err(e) => {
            tr.exc = Some(e);
            ST_EXC
        }
    }
}

/// [`h_sys`]'s operations.
pub const SYS_RTI: u32 = 0;
pub const SYS_RAISE: u32 = 1;

/// `exec_slot`'s model lines for `RAISE n`, without its per-call `format!`.
const RAISE_LINES: [&str; 16] = [
    "raise 0", "raise 1", "raise 2", "raise 3", "raise 4", "raise 5", "raise 6", "raise 7",
    "raise 8", "raise 9", "raise 10", "raise 11", "raise 12", "raise 13", "raise 14", "raise 15",
];

/// A translated `RTI` (`op` [`SYS_RTI`]) or `RAISE n` ([`SYS_RAISE`]), the parts of
/// `exec_slot`'s that touch the core event controller and the hooks, in its order: RTI clears
/// the level `cec::rti` names and IPEND[4], then reports `rti` (PRM p. 8-129); RAISE reports
/// `raise n`, then latches ILAT[n] for levels 1, 2 and 5 to 15 (p. 8-144). Translated code reads
/// RETI and leaves for the dispatcher after the call (the slow path's signature).
///
/// # Safety
/// As [`h_load`].
#[allow(unsafe_code)]
pub unsafe extern "C" fn h_sys(ctx: *mut Ctx, op: u32, n: u32) -> i64 {
    // SAFETY: as in `h_load`.
    let tr = unsafe { (*ctx).tr.as_mut().unwrap() };
    // SAFETY: as in `h_load` (the hooks see the progress `h_slow` would have set).
    tr.interp.progress = unsafe { (*ctx).progress() };
    if op == SYS_RTI && tr.interp.strict.self_nest {
        // the return address without a self-nested entry's bit 0, which translated code reads
        let r = &mut tr.interp.regs;
        (r.ipend, r.reti) = crate::interp::cec::rti_nest(r.ipend, r.reti);
        tr.interp.mmr_hook(cpu_api::MmrEvent::Line("rti"));
    } else if op == SYS_RTI {
        tr.interp.regs.ipend = crate::interp::cec::rti(tr.interp.regs.ipend);
        tr.interp.mmr_hook(cpu_api::MmrEvent::Line("rti"));
    } else {
        tr.interp
            .mmr_hook(cpu_api::MmrEvent::Line(RAISE_LINES[(n & 15) as usize]));
        if matches!(n, 1 | 2 | 5..=15) {
            tr.interp.regs.ilat |= 1 << n;
        }
    }
    ST_OK
}

/// The `func_entry` hook for a translated `CALL` to `target` (the slow path's signature).
///
/// # Safety
/// As [`h_load`].
#[allow(unsafe_code)]
pub unsafe extern "C" fn h_entry(ctx: *mut Ctx, target: u32, _: u32) -> i64 {
    // SAFETY: as in `h_load`.
    let tr = unsafe { (*ctx).tr.as_mut().unwrap() };
    if let Some(h) = tr.interp.hooks.func_entry.as_mut() {
        h(target);
    }
    ST_OK
}

/// `mac::mult32` for a `Dreg = Dreg * Dreg` (pure): `m` is the mode field with ASTAT.RND_MOD
/// in bit 4; the result is the value in bits 0..32 and V in bit 32. Translated code computes
/// it inline (`emit::mac`); this and the per-mode [`h_mult32_m`] are the
/// reference `tests/mac_inline.rs` and the test below compare against.
#[cfg(test)]
pub extern "C" fn h_mult32(a: u32, b: u32, m: u32) -> u64 {
    let (r, v) = crate::interp::mac::mult32(a, b, m & 15, m & 16 != 0);
    u64::from(r) | (u64::from(v) << 32)
}

/// [`h_mult32`] for one mode `M` (the instruction's constant mode field; bits 0..4 of `m` are
/// ignored, bit 4 is ASTAT.RND_MOD): the same `mac::mult32`, compiled for that mode.
#[cfg(test)]
pub extern "C" fn h_mult32_m<const M: u32>(a: u32, b: u32, m: u32) -> u64 {
    let (r, v) = crate::interp::mac::mult32(a, b, M, m & 16 != 0);
    u64::from(r) | (u64::from(v) << 32)
}

/// [`h_mult32_m`] by mode.
#[cfg(test)]
pub const H_MULT32: [extern "C" fn(u32, u32, u32) -> u64; 16] = [
    h_mult32_m::<0>,
    h_mult32_m::<1>,
    h_mult32_m::<2>,
    h_mult32_m::<3>,
    h_mult32_m::<4>,
    h_mult32_m::<5>,
    h_mult32_m::<6>,
    h_mult32_m::<7>,
    h_mult32_m::<8>,
    h_mult32_m::<9>,
    h_mult32_m::<10>,
    h_mult32_m::<11>,
    h_mult32_m::<12>,
    h_mult32_m::<13>,
    h_mult32_m::<14>,
    h_mult32_m::<15>,
];

/// A translated Dsp32Mac / Dsp32Mult slot (`Plan::Mac`): the interpreter's `apply_mac` on the
/// register file, with the sources and accumulators read before anything is written, as
/// `exec_insn` reads them from `rd` (the slot is slot 0 of its bundle, so the live registers
/// are the bundle's inputs). The caller has flushed its cached flags to ASTAT and reloads them
/// afterwards.
///
/// # Safety
/// `regs` must be the register file `Jit::run` was entered with, live for the call.
#[allow(unsafe_code)]
pub unsafe extern "C" fn h_mac(regs: *mut Regs, w: u32, kind: u32) {
    use crate::decode::MacKind;
    // SAFETY: the translated code passes its own `regs` parameter, the live register file
    // `Jit::run` was given; no Rust reference to it is held while translated code runs.
    let r = unsafe { &mut *regs };
    let kind = match kind {
        1 => MacKind::Trad,
        2 => MacKind::Mult16,
        3 => MacKind::Mult32,
        4 => MacKind::Cmplx,
        _ => return,
    };
    let (src0, src1) = (r.r[((w >> 3) & 7) as usize], r.r[(w & 7) as usize]);
    let (a0, a1) = (r.a0, r.a1);
    crate::interp::exec::apply_mac(r, src0, src1, a0, a1, kind, w);
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Every per-mode helper is `mac::mult32` (through the generic `h_mult32`) for that mode,
    /// both roundings, on edges (the fractional `MIN * MIN`, the rounding tie at bit 31, the
    /// unsigned and mixed extremes) and on pseudo-random operands.
    #[test]
    fn per_mode_mult32_matches_generic() {
        let edges = [
            0u32,
            1,
            2,
            0x7fff_ffff,
            0x8000_0000,
            0x8000_0001,
            0xffff_ffff,
            0xffff_fffe,
            0x0001_0000,
            0x0000_8000,
            0x4000_0000,
            0xc000_0000,
        ];
        let mut ops: Vec<(u32, u32)> = Vec::new();
        for &a in &edges {
            for &b in &edges {
                ops.push((a, b));
            }
        }
        // Products whose low word is exactly 0x8000_0000 (the round-to-even tie at bit 32
        // after the fractional shift) and its neighbours.
        ops.extend([
            (0x4000_0000, 1),
            (0x4000_0000, 3),
            (0xc000_0000, 1),
            (0x2000_0000, 2),
        ]);
        let mut x = 0x9e37_79b9_7f4a_7c15u64;
        for _ in 0..20_000 {
            x ^= x << 13;
            x ^= x >> 7;
            x ^= x << 17;
            ops.push((x as u32, (x >> 32) as u32));
        }
        for (mode, f) in H_MULT32.iter().enumerate() {
            for rnd in [0u32, 16] {
                for &(a, b) in &ops {
                    let m = mode as u32 | rnd;
                    assert_eq!(
                        f(a, b, m),
                        h_mult32(a, b, m),
                        "mode {mode} rnd {rnd} {a:#x} * {b:#x}"
                    );
                }
            }
        }
    }
}
